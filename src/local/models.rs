//! Allowlisted CPU model bundles shared by all workspaces of a local account.
use anyhow::{Context, Result, ensure};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config as BertConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    path::PathBuf,
    time::Duration,
};
use tempfile::NamedTempFile;
use tokenizers::{Tokenizer, TruncationParams};

use super::semantic::EmbeddingProvider;

const MAGIC: &[u8] = b"TOMTMDL1";
const MAX_TOKENS: usize = 512;
const BGE_INSTRUCTION: &str = "Represent this sentence for searching relevant passages: ";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum LocalModel {
    #[serde(rename = "potion-base-8m")]
    PotionBase8m,
    #[serde(rename = "bge-small-en-v1.5")]
    BgeSmallEnV15,
}

struct Artifact {
    name: &'static str,
    bytes: usize,
    sha256: &'static str,
}

impl Artifact {
    fn verify(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() == self.bytes && format!("{:x}", Sha256::digest(bytes)) == self.sha256,
            "model artifact failed verification: {}",
            self.name
        );
        Ok(())
    }
}

impl LocalModel {
    /// Prefer the transformer when both models are installed and no preference is configured.
    pub const ALL: [Self; 2] = [Self::BgeSmallEnV15, Self::PotionBase8m];

    pub fn parse(id: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|model| model.id() == id)
            .context("choose potion-base-8m or bge-small-en-v1.5")
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::PotionBase8m => "potion-base-8m",
            Self::BgeSmallEnV15 => "bge-small-en-v1.5",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PotionBase8m => "Potion Base 8M (static)",
            Self::BgeSmallEnV15 => "BGE Small EN v1.5 (transformer)",
        }
    }

    pub fn filename(self) -> String {
        format!("{}.tomtmodel", self.id())
    }

    pub(super) fn dimensions(self) -> usize {
        match self {
            Self::PotionBase8m => 256,
            Self::BgeSmallEnV15 => 384,
        }
    }

    fn repo(self) -> &'static str {
        match self {
            Self::PotionBase8m => "minishlab/potion-base-8M",
            Self::BgeSmallEnV15 => "BAAI/bge-small-en-v1.5",
        }
    }

    pub(super) fn revision(self) -> &'static str {
        match self {
            Self::PotionBase8m => "bf8b056651a2c21b8d2565580b8569da283cab23",
            Self::BgeSmallEnV15 => "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a",
        }
    }

    fn artifacts(self) -> &'static [Artifact] {
        match self {
            Self::PotionBase8m => &[
                Artifact {
                    name: "tokenizer.json",
                    bytes: 683_666,
                    sha256: "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50",
                },
                Artifact {
                    name: "model.safetensors",
                    bytes: 30_236_760,
                    sha256: "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2",
                },
            ],
            Self::BgeSmallEnV15 => &[
                Artifact {
                    name: "tokenizer.json",
                    bytes: 711_396,
                    sha256: "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
                },
                Artifact {
                    name: "model.safetensors",
                    bytes: 133_466_304,
                    sha256: "3c9f31665447c8911517620762200d2245a2518d6e7208acc78cd9db317e21ad",
                },
                Artifact {
                    name: "config.json",
                    bytes: 743,
                    sha256: "094f8e891b932f2000c92cfc663bac4c62069f5d8af5b5278c4306aef3084750",
                },
            ],
        }
    }

    pub fn size(self) -> u64 {
        (MAGIC.len()
            + self
                .artifacts()
                .iter()
                .map(|artifact| artifact.bytes)
                .sum::<usize>()) as u64
    }
}

#[derive(Clone)]
pub struct ModelStore(PathBuf);

impl ModelStore {
    pub fn shared() -> Result<Self> {
        let home = std::env::home_dir().context("cannot locate the home directory")?;
        ensure!(
            home.is_absolute(),
            "home directory must be an absolute path"
        );
        Ok(Self(home.join(".tomt")))
    }

    pub fn path(&self, model: LocalModel) -> PathBuf {
        self.0.join(model.filename())
    }

    pub fn installed(&self, model: LocalModel) -> bool {
        self.open(model).is_ok()
    }

    pub fn open(&self, model: LocalModel) -> Result<File> {
        ensure!(
            fs::symlink_metadata(&self.0)?.is_dir(),
            "model directory must not be a symlink"
        );
        let path = self.path(model);
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.len() == model.size(),
            "not a complete model bundle"
        );
        let mut file = File::open(path)?;
        let mut magic = [0; MAGIC.len()];
        file.read_exact(&mut magic)?;
        ensure!(magic == MAGIC, "invalid model bundle header");
        file.rewind()?;
        Ok(file)
    }

    pub fn install(&self, model: LocalModel) -> Result<PathBuf> {
        super::create_state_dir(&self.0)?;
        ensure!(
            fs::symlink_metadata(&self.0)?.is_dir(),
            "model directory must not be a symlink"
        );
        let path = self.path(model);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                self.read(model)
                    .context("existing bundle is invalid; remove it before reinstalling")?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(5)
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .new_agent();
        let mut temp = NamedTempFile::new_in(&self.0)?;
        temp.write_all(MAGIC)?;
        for artifact in model.artifacts() {
            let url = format!(
                "https://huggingface.co/{}/resolve/{}/{}?download=true",
                model.repo(),
                model.revision(),
                artifact.name
            );
            let mut response = agent
                .get(&url)
                .call()
                .with_context(|| format!("download {}", artifact.name))?;
            copy_artifact(response.body_mut().as_reader(), &mut temp, artifact)?;
        }
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(&path) {
            Ok(_) => super::sync_parent(&self.0)?,
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.read(model)?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(path)
    }

    fn read(&self, model: LocalModel) -> Result<Vec<Vec<u8>>> {
        let mut file = self.open(model)?;
        file.seek_relative(MAGIC.len() as i64)?;
        model
            .artifacts()
            .iter()
            .map(|artifact| {
                let mut bytes = vec![0; artifact.bytes];
                file.read_exact(&mut bytes)?;
                artifact.verify(&bytes)?;
                Ok(bytes)
            })
            .collect()
    }

    pub(super) fn load(&self, model: LocalModel) -> Result<Box<dyn EmbeddingProvider>> {
        let artifacts = self.read(model)?;
        let mut tokenizer = Tokenizer::from_bytes(&artifacts[0]).map_err(anyhow::Error::msg)?;
        tokenizer
            .with_padding(None)
            .with_truncation(Some(TruncationParams {
                max_length: MAX_TOKENS,
                ..Default::default()
            }))
            .map_err(anyhow::Error::msg)?;
        match model {
            LocalModel::PotionBase8m => {
                let mut weights =
                    candle_core::safetensors::load_buffer(&artifacts[1], &Device::Cpu)?;
                let embeddings = weights
                    .remove("embeddings")
                    .context("missing Potion token table")?;
                let unknown = tokenizer.token_to_id("[UNK]");
                Ok(Box::new(Potion {
                    tokenizer,
                    embeddings,
                    unknown,
                }))
            }
            LocalModel::BgeSmallEnV15 => {
                let config: BertConfig = serde_json::from_slice(&artifacts[2])?;
                let builder =
                    VarBuilder::from_slice_safetensors(&artifacts[1], DType::F32, &Device::Cpu)?;
                let bert = BertModel::load(builder, &config)?;
                Ok(Box::new(Bge { tokenizer, bert }))
            }
        }
    }
}

fn copy_artifact(mut input: impl Read, mut output: impl Write, artifact: &Artifact) -> Result<()> {
    let mut remaining = artifact.bytes + 1;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    while remaining > 0 {
        let capacity = remaining.min(buffer.len());
        let n = input.read(&mut buffer[..capacity])?;
        if n == 0 {
            break;
        }
        remaining -= n;
        output.write_all(&buffer[..n])?;
        digest.update(&buffer[..n]);
    }
    ensure!(
        remaining == 1 && format!("{:x}", digest.finalize()) == artifact.sha256,
        "download failed size or checksum verification: {}",
        artifact.name
    );
    Ok(())
}

struct Potion {
    tokenizer: Tokenizer,
    embeddings: Tensor,
    unknown: Option<u32>,
}

impl EmbeddingProvider for Potion {
    fn embed(&self, inputs: &[&str], _: Duration) -> Result<Vec<Vec<f32>>> {
        inputs
            .iter()
            .map(|&input| {
                let encoding = self
                    .tokenizer
                    .encode(input, false)
                    .map_err(anyhow::Error::msg)?;
                let ids: Vec<_> = encoding
                    .get_ids()
                    .iter()
                    .copied()
                    .filter(|&id| Some(id) != self.unknown)
                    .collect();
                if ids.is_empty() {
                    return Ok(vec![0.0; self.embeddings.dim(1)?]);
                }
                let ids = Tensor::new(ids.as_slice(), &Device::Cpu)?;
                Ok(self.embeddings.index_select(&ids, 0)?.mean(0)?.to_vec1()?)
            })
            .collect()
    }
}

struct Bge {
    tokenizer: Tokenizer,
    bert: BertModel,
}

impl EmbeddingProvider for Bge {
    fn embed(&self, inputs: &[&str], _: Duration) -> Result<Vec<Vec<f32>>> {
        inputs
            .iter()
            .map(|&input| {
                let encoding = self
                    .tokenizer
                    .encode(input, true)
                    .map_err(anyhow::Error::msg)?;
                let ids = Tensor::new(encoding.get_ids(), &Device::Cpu)?.unsqueeze(0)?;
                let types = ids.zeros_like()?;
                Ok(self
                    .bert
                    .forward(&ids, &types, None)?
                    .get(0)?
                    .get(0)?
                    .to_vec1()?)
            })
            .collect()
    }

    fn embed_query(&self, input: &str, timeout: Duration) -> Result<Vec<Vec<f32>>> {
        self.embed(&[&format!("{BGE_INSTRUCTION}{input}")], timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Source;
    use crate::local::semantic::{Semantic, Snapshot};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn rejects_wrong_size_or_hash_before_publish() {
        let artifact = Artifact {
            name: "fixture",
            bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        for bad in ["ab", "aaX", "abcd"] {
            assert!(copy_artifact(bad.as_bytes(), Vec::new(), &artifact).is_err());
        }
        let mut output = Vec::new();
        copy_artifact(&b"abc"[..], &mut output, &artifact).unwrap();
        assert_eq!(output, b"abc");
    }

    #[test]
    #[ignore = "requires both real bundles; set TOMT_TEST_MODEL_DIR to the directory containing them"]
    fn installed_models_find_the_apple_paraphrase() {
        let store = match std::env::var_os("TOMT_TEST_MODEL_DIR") {
            Some(dir) => ModelStore(dir.into()),
            None => ModelStore::shared().unwrap(),
        };
        let dir = tempfile::tempdir().unwrap();
        let bytes = include_str!("../../tests/fixtures/project.jsonl").replace(
            "The application uses port 8080.",
            "The most delicious apples are Gala apples",
        );
        let source = Source::parse(&bytes).unwrap();
        let snapshot = Snapshot::new(&dir.path().join("cache.sqlite3"), &bytes, &source);
        for model in LocalModel::ALL {
            let semantic = Semantic::local(&store, model).unwrap();
            semantic.update(&snapshot, &AtomicBool::new(false)).unwrap();
            let query = semantic.query("best type of apples").unwrap();
            let hits = semantic
                .matches(source.header().source_id, &snapshot, &query)
                .unwrap();
            assert_eq!(
                hits.first()
                    .map(|hit| hit.fact.fact_id.to_string())
                    .as_deref(),
                Some("00000103-0000-4000-8000-000000000000"),
                "{}",
                model.id()
            );
        }
    }
}
