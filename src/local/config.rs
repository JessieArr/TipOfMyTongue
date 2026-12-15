use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub(super) state_dir: PathBuf,
    pub(super) sources: Vec<Registration>,
    #[serde(default)]
    pub(super) clients: BTreeMap<String, Grants>,
    #[serde(default = "default_poll_ms")]
    pub(super) poll_ms: u64,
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
}

fn default_poll_ms() -> u64 {
    2_000
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("open config {}", path.display()))?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("parse config {}", path.display()))?;
        let base = path.parent().context("config has no parent directory")?;
        ensure!(config.poll_ms >= 100, "poll_ms must be at least 100");
        ensure!(!config.state_dir.as_os_str().is_empty(), "empty state_dir");
        config.state_dir = base.join(&config.state_dir);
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
