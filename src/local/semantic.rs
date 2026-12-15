//! Optional embeddings. The worker publishes complete, disposable snapshots;
//! queries only use snapshots that match the current validated source bytes.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, ffi, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::{LocalModel, ModelStore};
use crate::format::{Change, FactRef, Source};

const BATCH_SIZE: usize = 16;
const INPUT_BYTES: usize = 4096;
const CACHE_ID: i32 = 0x544f4d56;
pub(super) const MAX_HITS: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EmbeddingConfig {
    address: SocketAddr,
    model: String,
    model_version: String,
    dimensions: usize,
    #[serde(default = "default_similarity")]
    min_similarity: f64,
}

fn default_similarity() -> f64 {
    0.45
}

impl EmbeddingConfig {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.address.ip().is_loopback(),
            "embedding address must be loopback"
        );
        ensure!(
            !self.model.trim().is_empty() && !self.model_version.trim().is_empty(),
            "embeddings require a model and model_version"
        );
        ensure!(
            (1..=4096).contains(&self.dimensions),
            "embedding dimensions must be 1–4096"
        );
        ensure!(
            (0.0..=1.0).contains(&self.min_similarity),
            "min_similarity must be between 0 and 1"
        );
        Ok(())
    }
}

pub(super) trait EmbeddingProvider: Send + Sync {
    /// Must return one vector per input, in order, or fail the whole call.
    fn embed(&self, inputs: &[&str], timeout: Duration) -> Result<Vec<Vec<f32>>>;

    fn embed_query(&self, input: &str, timeout: Duration) -> Result<Vec<Vec<f32>>> {
        self.embed(&[input], timeout)
    }
}

struct Ollama {
    agent: ureq::Agent,
    url: String,
    model: String,
}

impl EmbeddingProvider for Ollama {
    fn embed(&self, inputs: &[&str], timeout: Duration) -> Result<Vec<Vec<f32>>> {
        #[derive(Deserialize)]
        struct Response {
            embeddings: Vec<Vec<f32>>,
        }

        let status = self
            .agent
            .post(&self.url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .send_json(serde_json::json!({
                "model": self.model,
                "input": inputs,
                "truncate": true,
            }))?;
        ensure!(
            status.status().is_success(),
            "embedding service returned an error"
        );
        let response: Response = status
            .into_body()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_json()?;
        Ok(response.embeddings)
    }
}

pub(crate) struct Semantic {
    provider: Box<dyn EmbeddingProvider>,
    model_key: Vec<u8>,
    dimensions: usize,
    min_similarity: f64,
    pub(crate) local_model: Option<LocalModel>,
}

impl Semantic {
    pub(super) fn new(config: &EmbeddingConfig) -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .build()
            .new_agent();
        let provider = Box::new(Ollama {
            agent,
            url: format!("http://{}/api/embed", config.address),
            model: config.model.clone(),
        });
        Self::with_provider(config, provider)
    }

    pub(super) fn with_provider(
        config: &EmbeddingConfig,
        provider: Box<dyn EmbeddingProvider>,
    ) -> Self {
        let key = serde_json::json!([
            "ollama/fact-input-v1",
            config.address,
            config.model,
            config.model_version,
            config.dimensions
        ]);
        Self {
            provider,
            model_key: digest(key.to_string().as_bytes()),
            dimensions: config.dimensions,
            min_similarity: config.min_similarity,
            local_model: None,
        }
    }

    pub(super) fn local(store: &ModelStore, model: LocalModel) -> Result<Self> {
        let dimensions = model.dimensions();
        let key = format!(
            "cpu/fact-input-v1/{}/{}/{dimensions}",
            model.id(),
            model.revision()
        );
        Ok(Self {
            provider: store.load(model)?,
            model_key: digest(key.as_bytes()),
            dimensions,
            min_similarity: default_similarity(),
            local_model: Some(model),
        })
    }

    fn embed(&self, inputs: &[&str], timeout: Duration) -> Result<Vec<Vec<u8>>> {
        self.normalize(self.provider.embed(inputs, timeout)?, inputs.len())
    }

    fn normalize(&self, vectors: Vec<Vec<f32>>, count: usize) -> Result<Vec<Vec<u8>>> {
        ensure!(vectors.len() == count, "unexpected embedding count");
        vectors
            .into_iter()
            .map(|v| {
                // Normalize in f64 before converting to sqlite-vec's native f32 blob.
                let norm = v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
                ensure!(
                    v.len() == self.dimensions && norm.is_finite(),
                    "invalid embedding vector"
                );
                if norm == 0.0 {
                    return Ok(Vec::new()); // No known tokens; not a semantic candidate.
                }
                Ok(v.into_iter()
                    .flat_map(|x| ((f64::from(x) / norm) as f32).to_ne_bytes())
                    .collect())
            })
            .collect()
    }

    pub(crate) fn query(&self, input: &str) -> Option<Vec<u8>> {
        let vectors = self
            .provider
            .embed_query(input, Duration::from_secs(3))
            .ok()?;
        self.normalize(vectors, 1)
            .ok()?
            .pop()
            .filter(|vector| !vector.is_empty())
    }

    /// Outside the service lock. Cache publications are atomic.
    pub(crate) fn update(&self, snapshot: &Snapshot, stopping: &AtomicBool) -> Result<()> {
        let old_cache = open_cache(&snapshot.path)?;
        let replacing = old_cache.is_some();
        let prior = old_cache.filter(|db| {
            db.query_row("SELECT model FROM metadata", [], |r| r.get::<_, Vec<u8>>(0))
                .is_ok_and(|key| key == self.model_key)
        });
        if prior
            .as_ref()
            .is_some_and(|db| self.is_current(db, snapshot))
        {
            return Ok(());
        }
        let parent = snapshot.path.parent().context("missing index parent")?;
        super::create_state_dir(parent)?;
        let file = NamedTempFile::new_in(parent)?;
        let mut db = connect(file.path(), false)?;
        db.pragma_update(None, "application_id", CACHE_ID)?;
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE metadata (model BLOB NOT NULL, snapshot BLOB NOT NULL);
            CREATE TABLE vectors (revision TEXT PRIMARY KEY, resource TEXT NOT NULL,
                content BLOB NOT NULL, vector BLOB NOT NULL);",
        )?;
        {
            let mut insert = tx.prepare("INSERT INTO vectors VALUES (?1, ?2, ?3, ?4)")?;
            let mut reuse = prior.as_ref().and_then(|db| db.prepare(
                "SELECT vector FROM vectors WHERE revision = ?1 AND content = ?2 AND length(vector) IN (0, ?3)"
            ).ok());
            for chunk in snapshot.facts.chunks(BATCH_SIZE) {
                if stopping.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let mut missing = Vec::new();
                for fact in chunk {
                    let cached = reuse.as_mut().and_then(|stmt| {
                        stmt.query_row(
                            params![fact.revision, fact.content, (self.dimensions * 4) as i64],
                            |row| row.get::<_, Vec<u8>>(0),
                        )
                        .optional()
                        .ok()
                        .flatten()
                    });
                    if let Some(vector) = cached {
                        insert.execute(params![
                            fact.revision,
                            fact.resource,
                            fact.content,
                            vector
                        ])?;
                    } else {
                        missing.push(fact);
                    }
                }
                if !missing.is_empty() {
                    let inputs: Vec<_> = missing.iter().map(|fact| fact.input.as_str()).collect();
                    for (fact, vector) in missing
                        .into_iter()
                        .zip(self.embed(&inputs, Duration::from_secs(15))?)
                    {
                        insert.execute(params![
                            fact.revision,
                            fact.resource,
                            fact.content,
                            vector
                        ])?;
                    }
                }
            }
        }
        tx.execute(
            "INSERT INTO metadata VALUES (?1, ?2)",
            params![self.model_key, snapshot.digest],
        )?;
        tx.commit()?;
        drop(db);
        drop(prior);
        if replacing && open_cache(&snapshot.path)?.is_some() {
            file.persist(&snapshot.path)?;
        } else {
            file.persist_noclobber(&snapshot.path)?;
        }
        Ok(())
    }

    fn is_current(&self, db: &Connection, snapshot: &Snapshot) -> bool {
        db.query_row(
            "SELECT 1 FROM metadata WHERE model = ?1 AND snapshot = ?2",
            params![self.model_key, snapshot.digest],
            |_| Ok(()),
        )
        .is_ok()
    }

    pub(super) fn matches(
        &self,
        source: Uuid,
        snapshot: &Snapshot,
        query: &[u8],
    ) -> Result<Vec<Hit>> {
        let db = open_cache(&snapshot.path)?.context("semantic snapshot not ready")?;
        ensure!(
            self.is_current(&db, snapshot),
            "semantic snapshot not ready"
        );
        // Euclidean distance between unit vectors is monotonic with cosine similarity.
        // sqlite-vec performs a portable, exact scan; no external extension is loaded.
        let mut stmt = db.prepare(
            "SELECT resource, revision, distance FROM (
            SELECT resource, revision, CASE WHEN length(vector) > 0 THEN vec_distance_l2(vector, ?1) END AS distance FROM vectors
        ) WHERE distance <= ?2 ORDER BY distance, resource, revision",
        )?;
        let mut rows = stmt.query(params![query, (2.0 * (1.0 - self.min_similarity)).sqrt()])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            hits.push(Hit {
                fact: FactRef {
                    source_id: source,
                    fact_id: row.get::<_, String>(0)?.parse()?,
                },
                revision: row.get::<_, String>(1)?.parse()?,
                distance: row.get(2)?,
            });
        }
        Ok(hits)
    }
}

pub(super) struct Hit {
    pub fact: FactRef,
    pub revision: Uuid,
    pub distance: f64,
}

pub(crate) struct Snapshot {
    path: PathBuf,
    digest: Vec<u8>,
    facts: Vec<FactInput>,
}

struct FactInput {
    revision: String,
    resource: String,
    input: String,
    content: Vec<u8>,
}

impl Snapshot {
    pub(super) fn new(cache_path: &Path, bytes: &str, source: &Source) -> Self {
        let facts = source
            .revisions()
            .iter()
            .filter_map(|row| {
                let rev = &row.revision;
                let Change::Fact {
                    assertion, tags, ..
                } = &rev.change
                else {
                    return None;
                };
                if !source.heads()[&rev.resource_id].contains(&rev.revision_id) {
                    return None;
                }
                let mut input = assertion.clone();
                if !tags.is_empty() {
                    input.push('\n');
                    input.push_str(&tags.join(" "));
                }
                input.truncate(input.floor_char_boundary(INPUT_BYTES.min(input.len())));
                Some(FactInput {
                    revision: rev.revision_id.to_string(),
                    resource: rev.resource_id.to_string(),
                    content: digest(input.as_bytes()),
                    input,
                })
            })
            .collect();
        Self {
            path: cache_path.to_owned(),
            digest: digest(bytes.as_bytes()),
            facts,
        }
    }
}

fn digest(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

fn open_cache(path: &Path) -> Result<Option<Connection>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file(),
        "embedding cache path is not a regular file"
    );
    let db = connect(path, true)?;
    let id: i32 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    ensure!(
        id == CACHE_ID,
        "refusing to replace a file that is not a Tomt embedding cache"
    );
    Ok(Some(db))
}

fn connect(path: &Path, read_only: bool) -> Result<Connection> {
    static REGISTERED: OnceLock<i32> = OnceLock::new();
    let rc = *REGISTERED.get_or_init(|| {
        // SQLite's auto-extension API erases the callback type. The statically
        // linked sqlite3_vec_init has the SQLite extension initializer ABI.
        unsafe {
            ffi::sqlite3_auto_extension(Some(std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(
                    *mut ffi::sqlite3,
                    *mut *mut std::ffi::c_char,
                    *const ffi::sqlite3_api_routines,
                ) -> std::ffi::c_int,
            >(
                sqlite_vec::sqlite3_vec_init as *const ()
            )))
        }
    });
    ensure!(
        rc == ffi::SQLITE_OK,
        "register bundled sqlite-vec (SQLite error {rc})"
    );
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    Ok(Connection::open_with_flags(path, flags)?)
}
