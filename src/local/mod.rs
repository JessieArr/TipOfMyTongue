//! Local, file-backed service. SQLite is a replaceable projection of JSONL.
mod catalog;
mod config;
mod index;
mod models;
mod search;
mod semantic;
#[cfg(test)]
mod semantic_tests;
mod tags;
mod write;

pub use catalog::*;
pub use config::Config;
pub use models::{LocalModel, ModelStore};
pub use search::*;
pub use tags::TagMutation;
pub use write::WriteError;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
pub(crate) use semantic::Semantic;
use semantic::Snapshot as VectorSnapshot;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::format::{Header, Source};

pub struct Service {
    config: Config,
    installation_id: Uuid,
    sources: BTreeMap<Uuid, Mutex<Slot>>,
    observer: Option<fn(&SourceEvent)>,
    semantic: Option<Arc<Semantic>>,
    _state_lock: File,
}

struct Slot {
    path: PathBuf,
    index_path: PathBuf,
    embedding_cache: Option<PathBuf>,
    ready: Option<Ready>,
    problem: Option<String>,
}

struct Ready {
    bytes: String,
    header: Header,
    index: Connection,
    snapshot: Option<Arc<VectorSnapshot>>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum SourceEvent {
    Ready { source_id: Uuid },
    Changed { source_id: Uuid },
    Unavailable { source_id: Uuid, error: String },
}

impl Service {
    pub fn open(mut config: Config) -> Result<Self> {
        create_state_dir(&config.state_dir)?;
        config.state_dir = config.state_dir.canonicalize()?;
        let semantic = select_semantic(&config).map(Arc::new);
        let mut sources = BTreeMap::new();
        for registration in &config.sources {
            let path = &registration.path;
            let name = path
                .file_name()
                .context("registered path has no file name")?;
            let parent = path.parent().context("registered path has no parent")?;
            let path = parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_owned())
                .join(name);
            ensure!(
                !path.starts_with(&config.state_dir),
                "registered sources must be outside the state directory: {}",
                path.display()
            );
            let embedding_cache = semantic.as_ref().map(|_| {
                if let Some(dir) = &config.embedding_cache_dir {
                    dir.join(format!(
                        "index-{}.tomt-vectors.sqlite3",
                        registration.source_id
                    ))
                } else {
                    let mut cache = path.as_os_str().to_owned();
                    cache.push(".tomt-vectors.sqlite3");
                    PathBuf::from(cache)
                }
            });
            sources.insert(
                registration.source_id,
                Mutex::new(Slot {
                    path,
                    index_path: config
                        .state_dir
                        .join(format!("index-{}.sqlite3", registration.source_id)),
                    embedding_cache,
                    ready: None,
                    problem: None,
                }),
            );
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(config.state_dir.join("daemon.lock"))?;
        lock.try_lock()
            .context("lock local state directory (is another tomt process using it?)")?;
        let installation_id = installation_id(&config.state_dir)?;
        Ok(Self {
            config,
            installation_id,
            sources,
            observer: None,
            semantic,
            _state_lock: lock,
        })
    }

    pub fn installation_id(&self) -> Uuid {
        self.installation_id
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_millis(self.config.poll_ms)
    }

    pub(crate) fn semantic(&self) -> Option<Arc<Semantic>> {
        self.semantic.clone()
    }

    pub(crate) fn can_manage_models(&self, client: &str) -> bool {
        self.config
            .clients
            .get(client)
            .is_some_and(|grants| grants.manage_models)
    }

    pub(crate) fn semantic_snapshots(&mut self) -> Vec<Arc<VectorSnapshot>> {
        self.sources
            .values_mut()
            .filter_map(|slot| {
                slot.get_mut()
                    .expect("source mutex poisoned")
                    .ready
                    .as_ref()?
                    .snapshot
                    .clone()
            })
            .collect()
    }

    /// Observe state transitions even when reconciliation runs inside a request.
    pub(crate) fn observe_sources(&mut self, observer: fn(&SourceEvent)) {
        self.observer = Some(observer);
    }

    /// Reconcile against the authoritative files. Call once at daemon startup,
    /// then periodically; search also reconciles before consulting an index.
    pub fn reconcile(&mut self) -> Vec<SourceEvent> {
        self.refresh(false)
    }

    /// Rebuild every readable, valid registered file even if its bytes have not changed.
    pub fn reindex(&mut self) -> Vec<SourceEvent> {
        self.refresh(true)
    }

    fn refresh(&mut self, force: bool) -> Vec<SourceEvent> {
        let mut snapshots = BTreeMap::new();
        let mut observed = BTreeMap::<Uuid, usize>::new();
        for (&id, slot) in &mut self.sources {
            let slot = slot.get_mut().expect("source mutex poisoned");
            let snapshot = (|| -> Result<_> {
                let bytes = read_source(&slot.path)?;
                let source = match &slot.ready {
                    Some(ready) if !force && ready.bytes == bytes => {
                        *observed.entry(ready.header.source_id).or_default() += 1;
                        return Ok(None);
                    }
                    _ => Source::parse(&bytes)
                        .with_context(|| format!("invalid source {}", slot.path.display()))?,
                };
                *observed.entry(source.header().source_id).or_default() += 1;
                Ok(Some((bytes, source)))
            })();
            snapshots.insert(id, snapshot);
        }
        let mut events = Vec::new();
        for (id, snapshot) in snapshots {
            let slot = self
                .sources
                .get_mut(&id)
                .unwrap()
                .get_mut()
                .expect("source mutex poisoned");
            let outcome = snapshot.and_then(|snapshot| {
                let actual = snapshot
                    .as_ref()
                    .map_or(id, |(_, source)| source.header().source_id);
                ensure!(
                    observed[&actual] == 1,
                    "duplicate source UUID {actual} across registered paths"
                );
                ensure!(actual == id, "expected source UUID {id}, found {actual}");
                if let Some((bytes, source)) = snapshot {
                    let changed = slot.ready.as_ref().is_some_and(|old| old.bytes != bytes);
                    slot.install_index(bytes, &source)?;
                    Ok(Some(if changed {
                        SourceEvent::Changed { source_id: id }
                    } else {
                        SourceEvent::Ready { source_id: id }
                    }))
                } else {
                    Ok(None)
                }
            });
            match outcome {
                Ok(event) => {
                    slot.problem = None;
                    events.extend(event);
                }
                Err(error) => {
                    slot.ready = None;
                    let error = format!("{error:#}");
                    if force || slot.problem.as_ref() != Some(&error) {
                        events.push(SourceEvent::Unavailable {
                            source_id: id,
                            error: error.clone(),
                        });
                    }
                    slot.problem = Some(error);
                }
            }
        }
        if let Some(observer) = self.observer {
            events.iter().for_each(observer);
        }
        events
    }
}

impl Slot {
    fn install_index(&mut self, bytes: String, source: &Source) -> Result<()> {
        self.ready = None; // Close old connection before replacing the database.
        let index = index::rebuild(&self.index_path, source)
            .with_context(|| format!("rebuild index {}", self.index_path.display()))?;
        let snapshot = self
            .embedding_cache
            .as_ref()
            .map(|path| Arc::new(VectorSnapshot::new(path, &bytes, source)));
        self.ready = Some(Ready {
            bytes,
            header: source.header().clone(),
            index,
            snapshot,
        });
        Ok(())
    }
}

fn select_semantic(config: &Config) -> Option<Semantic> {
    if let Some(ollama) = &config.embeddings {
        return Some(Semantic::new(ollama));
    }
    if !config.auto_local_embeddings && config.local_embedding_model.is_none() {
        return None;
    }
    let store = ModelStore::shared().ok()?;
    let candidates = config
        .local_embedding_model
        .as_ref()
        .map_or(&LocalModel::ALL[..], std::slice::from_ref);
    for &model in candidates {
        if store.installed(model) {
            match Semantic::local(&store, model) {
                Ok(semantic) => return Some(semantic),
                Err(error) => eprintln!("tomt: could not load {}: {error:#}", model.id()),
            }
        } else if config.local_embedding_model.is_some() {
            eprintln!(
                "tomt: {} not installed; use tomt model install {}",
                model.id(),
                model.id()
            );
        }
    }
    None
}

fn create_state_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .with_context(|| format!("create state directory {}", path.display()))
}

fn read_source(path: &Path) -> Result<String> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("stat source {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "source is not a regular file: {}",
        path.display()
    );
    fs::read_to_string(path).with_context(|| format!("read source {}", path.display()))
}

fn installation_id(state: &Path) -> Result<Uuid> {
    let path = state.join("installation-id");
    match fs::read_to_string(&path) {
        Ok(contents) => {
            let id: Uuid = contents
                .trim()
                .parse()
                .context("invalid local installation ID")?;
            ensure!(!id.is_nil(), "nil local installation ID");
            Ok(id)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let id = Uuid::new_v4();
            let mut temp = NamedTempFile::new_in(state)?;
            writeln!(temp, "{id}")?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(path)?;
            sync_parent(state)?;
            Ok(id)
        }
        Err(e) => Err(e).context("read local installation ID"),
    }
}

fn sync_parent(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
