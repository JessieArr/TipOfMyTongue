use super::{LocalModel, create_state_dir, read_source, semantic::EmbeddingConfig, sync_parent};
use crate::format::{Header, Record, Source, SourceType, VERSION};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const LOCAL_BROWSER: &str = "browser";

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AuthMode {
    None,
    Bearer,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub(super) state_dir: PathBuf,
    pub(super) sources: Vec<Registration>,
    #[serde(default)]
    pub(super) clients: BTreeMap<String, Grants>,
    #[serde(default = "default_poll_ms")]
    pub(super) poll_ms: u64,
    #[serde(default = "default_listen")]
    pub(crate) listen: SocketAddr,
    pub(super) embeddings: Option<EmbeddingConfig>,
    pub(super) local_embedding_model: Option<LocalModel>,
    #[serde(default = "auto_local_embeddings")]
    pub(super) auto_local_embeddings: bool,
    pub(super) embedding_cache_dir: Option<PathBuf>,
    auth: Option<AuthMode>,
    anonymous_client: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    pub source_id: Uuid,
    pub path: PathBuf,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Grants {
    #[serde(default)]
    pub read: BTreeSet<Uuid>,
    #[serde(default)]
    pub write: BTreeSet<Uuid>,
    pub(super) token_env: Option<String>,
    #[serde(default)]
    pub(super) manage_models: bool,
}

fn auto_local_embeddings() -> bool {
    true
}

fn default_poll_ms() -> u64 {
    2_000
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8765))
}

impl Config {
    /// Set up the implicit single-source workspace without replacing any existing file.
    pub fn bootstrap(directory: &Path) -> Result<Self> {
        let directory = directory
            .canonicalize()
            .context("open local workspace directory")?;
        let state_dir = directory.join(".tomt");
        create_state_dir(&state_dir)?;
        let metadata = fs::symlink_metadata(&state_dir)?;
        ensure!(
            metadata.is_dir(),
            "{} must be a local directory, not a symlink",
            state_dir.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "{} must be private (chmod 700)",
                state_dir.display()
            );
        }
        let path = directory.join("memory.jsonl");
        let pin = state_dir.join("source-id");
        if !file_exists(&pin)? {
            if !file_exists(&path)? {
                let header = Record::Source(Header {
                    version: VERSION,
                    source_id: Uuid::new_v4(),
                    source_type: SourceType::Generic,
                    identifier: "Local memory".into(),
                    project_keys: Vec::new(),
                });
                let mut bytes = serde_json::to_vec(&header)?;
                bytes.push(b'\n');
                create_once(&path, &bytes)?;
            }
            let bytes = read_source(&path)?;
            let source = Source::parse(&bytes)
                .with_context(|| format!("cannot adopt existing {}", path.display()))?;
            create_once(&pin, format!("{}\n", source.header().source_id).as_bytes())?;
        }
        let source_id: Uuid = read_source(&pin)?
            .trim()
            .parse()
            .context("invalid local source UUID")?;
        ensure!(!source_id.is_nil(), "nil local source UUID");

        let grants = Grants {
            read: [source_id].into(),
            write: [source_id].into(),
            token_env: None,
            manage_models: true,
        };
        Ok(Self {
            state_dir,
            sources: vec![Registration { source_id, path }],
            clients: [(LOCAL_BROWSER.to_owned(), grants)].into(),
            poll_ms: default_poll_ms(),
            listen: default_listen(),
            embeddings: None,
            local_embedding_model: None,
            auto_local_embeddings: true,
            embedding_cache_dir: None,
            auth: None,
            anonymous_client: None,
        })
    }

    /// Select the local caller, or return None when bearer credentials are required.
    /// Existing token configurations remain protected even without an explicit mode.
    pub(crate) fn prepare_http(&mut self) -> Result<Option<String>> {
        let has_tokens = self.token_environments().next().is_some();
        let bearer = self
            .auth
            .map_or(has_tokens, |mode| matches!(mode, AuthMode::Bearer));
        if bearer {
            ensure!(
                self.anonymous_client.is_none(),
                "anonymous_client cannot be used with bearer auth"
            );
            ensure!(
                has_tokens,
                "configure at least one client's token_env for bearer auth"
            );
            return Ok(None);
        }
        ensure!(!has_tokens, "remove token_env settings to use auth: none");
        if let Some(name) = &self.anonymous_client {
            ensure!(
                self.clients.contains_key(name),
                "anonymous_client must name a configured client"
            );
            return Ok(Some(name.clone()));
        }
        if self.clients.is_empty() {
            let ids: BTreeSet<_> = self.sources.iter().map(|source| source.source_id).collect();
            self.clients.insert(
                LOCAL_BROWSER.to_owned(),
                Grants {
                    read: ids.clone(),
                    write: ids,
                    token_env: None,
                    manage_models: true,
                },
            );
        }
        ensure!(
            self.clients.len() == 1,
            "set anonymous_client to select which grants local callers receive"
        );
        Ok(self.clients.keys().next().cloned())
    }

    pub(crate) fn token_environments(&self) -> impl Iterator<Item = (&str, &str)> {
        self.clients
            .iter()
            .filter_map(|(name, grants)| Some((name.as_str(), grants.token_env.as_deref()?)))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("open config {}", path.display()))?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("parse config {}", path.display()))?;
        let base = path.parent().context("config has no parent directory")?;
        ensure!(config.poll_ms >= 100, "poll_ms must be at least 100");
        ensure!(
            config.listen.ip().is_loopback(),
            "HTTP listen address must be loopback"
        );
        ensure!(!config.state_dir.as_os_str().is_empty(), "empty state_dir");
        config.state_dir = base.join(&config.state_dir);
        if let Some(cache) = &mut config.embedding_cache_dir {
            ensure!(!cache.as_os_str().is_empty(), "empty embedding_cache_dir");
            *cache = base.join(&*cache);
        }
        if let Some(embeddings) = &config.embeddings {
            embeddings.validate()?;
        }
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for source in &mut config.sources {
            ensure!(!source.source_id.is_nil(), "nil registered source UUID");
            ensure!(
                ids.insert(source.source_id),
                "duplicate registered source UUID {}",
                source.source_id
            );
            ensure!(!source.path.as_os_str().is_empty(), "empty source path");
            source.path = base.join(&source.path);
            ensure!(
                paths.insert(source.path.clone()),
                "duplicate registered path {}",
                source.path.display()
            );
        }
        for (client, grants) in &config.clients {
            ensure!(!client.trim().is_empty(), "blank client name");
            if let Some(name) = &grants.token_env {
                ensure!(
                    !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid token_env for client {client}"
                );
            }
            for id in grants.read.union(&grants.write) {
                ensure!(
                    ids.contains(id),
                    "client {client} grants unregistered source {id}"
                );
            }
        }
        Ok(config)
    }
}

fn file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "{} must be a regular file",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn create_once(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("initial file has no parent directory")?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => sync_parent(parent)?,
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error).with_context(|| format!("initialize {}", path.display())),
    }
    Ok(())
}
