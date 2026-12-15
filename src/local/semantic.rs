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

use crate::format::{Change, FactRef, Source};

const BATCH_SIZE: usize = 16;
const INPUT_BYTES: usize = 4096;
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
        }
    }

    fn embed(&self, inputs: &[&str], timeout: Duration) -> Result<Vec<Vec<u8>>> {
        let vectors = self.provider.embed(inputs, timeout)?;
        ensure!(vectors.len() == inputs.len(), "unexpected embedding count");
        vectors
            .into_iter()
            .map(|v| {
                // Normalize in f64 before converting to sqlite-vec's native f32 blob.
                let norm = v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
                ensure!(
                    v.len() == self.dimensions && norm.is_finite() && norm > 0.0,
                    "invalid embedding vector"
                );
                Ok(v.into_iter()
                    .flat_map(|x| ((f64::from(x) / norm) as f32).to_ne_bytes())
                    .collect())
            })
            .collect()
    }

    pub(crate) fn query(&self, input: &str) -> Option<Vec<u8>> {
        self.embed(&[input], Duration::from_secs(3)).ok()?.pop()
    }

    /// Outside the service lock: there is at most one publisher per state directory.
    pub(crate) fn update(&self, snapshot: &Snapshot, stopping: &AtomicBool) -> Result<()> {
        let prior = connect(&snapshot.path, true).ok().filter(|db| {
            db.query_row("SELECT model FROM metadata", [], |r| r.get::<_, Vec<u8>>(0))
                .is_ok_and(|key| key == self.model_key)
        });
        if prior
            .as_ref()
            .is_some_and(|db| self.is_current(db, snapshot))
        {
            return Ok(());
        }
        let file = NamedTempFile::new_in(snapshot.path.parent().context("missing index parent")?)?;
        let mut db = connect(file.path(), false)?;
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE metadata (model BLOB NOT NULL, snapshot BLOB NOT NULL);
            CREATE TABLE vectors (revision TEXT PRIMARY KEY, resource TEXT NOT NULL,
                content BLOB NOT NULL, vector BLOB NOT NULL);",
        )?;
        {
            let mut insert = tx.prepare("INSERT INTO vectors VALUES (?1, ?2, ?3, ?4)")?;
            let mut reuse = prior.as_ref().and_then(|db| db.prepare(
                "SELECT vector FROM vectors WHERE revision = ?1 AND content = ?2 AND length(vector) = ?3"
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
        file.persist(&snapshot.path)?;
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
        let db = connect(&snapshot.path, true)?;
        ensure!(
            self.is_current(&db, snapshot),
            "semantic snapshot not ready"
        );
        // Euclidean distance between unit vectors is monotonic with cosine similarity.
        // sqlite-vec performs a portable, exact scan; no external extension is loaded.
        let mut stmt = db.prepare(
            "SELECT resource, revision, distance FROM (
            SELECT resource, revision, vec_distance_l2(vector, ?1) AS distance FROM vectors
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
    pub(super) fn new(index_path: &Path, bytes: &str, source: &Source) -> Self {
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
            path: index_path.with_extension("vectors.sqlite3"),
            digest: digest(bytes.as_bytes()),
            facts,
        }
    }
}

fn digest(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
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
