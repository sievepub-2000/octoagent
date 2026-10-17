//! The embedding gateway's shared pieces (2026-10-17): what the app writes for it, what it
//! reads, and how it runs the model on this computer.
//!
//! `octoagent-embed` answers at [`crate::EMBED_URL`] for WeKnora and OctoAgent's own knowledge
//! base and memory. It sends text to a cloud service running the same bge-m3 first, so vectors
//! from either side can be mixed, and falls back to llama.cpp on this computer
//! ([`LOCAL_PORT`], started when needed) when the cloud is off, unanswered or out of quota.
//! The app writes [`GATEWAY_FILE`] from its settings; the API key stays in the credential store.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The gateway's settings file, in its folder (`extensions\services\embedding`).
pub const GATEWAY_FILE: &str = "gateway.json";
/// Where llama.cpp listens, on this computer only.
pub const LOCAL_PORT: u16 = 8091;
/// The model file under `models\`: bge-m3, 4-bit (about 0.4 GB).
pub const MODEL_FILE: &str = "bge-m3-Q4_K_M.gguf";
/// Longest single input, in characters, on either side: llama.cpp holds a whole input in one
/// batch of [`LOCAL_BATCH`] tokens, and bge-m3 needs at most about one token per character.
pub const MAX_INPUT_CHARS: usize = 1500;
/// llama.cpp's context and batch size.
pub const LOCAL_BATCH: u32 = 2048;
/// The model profile the app creates for the cloud side.
pub const CLOUD_EMBED_PROFILE: &str = "cloud-embed";
/// Its default service: SiliconFlow's BAAI/bge-m3 (OpenAI-compatible, 1024 dimensions).
pub const CLOUD_BASE_URL: &str = "https://api.siliconflow.cn/v1";
/// Its model name there.
pub const CLOUD_MODEL: &str = "BAAI/bge-m3";

/// What the gateway reads from [`GATEWAY_FILE`]. Missing or unreadable: this computer only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayConfig {
    /// The cloud side; `None` when the user turned cloud embeddings off or chose no profile.
    pub cloud: Option<CloudUpstream>,
}

/// A cloud service running bge-m3 with 1024-dimension vectors.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudUpstream {
    /// OpenAI-compatible base address (`…/v1`).
    pub base_url: String,
    /// The model's name there.
    pub model: String,
    /// Credential-store account holding the API key (`llm/<profile>`); never the key itself.
    pub key_account: String,
    /// Explicit HTTP proxy, as in the app's model settings.
    pub proxy: Option<String>,
}

impl GatewayConfig {
    /// The settings in `dir`; the default when there are none.
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join(GATEWAY_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Write the settings to `dir` unless they are already there; `Ok(true)` when written.
    ///
    /// # Errors
    /// The file could not be written.
    pub fn save(&self, dir: &Path) -> std::io::Result<bool> {
        if Self::load(dir) == *self && dir.join(GATEWAY_FILE).is_file() {
            return Ok(false);
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(dir.join(GATEWAY_FILE), text)?;
        Ok(true)
    }
}

/// The model file in `dir`: [`MODEL_FILE`], else the only `.gguf` in `models\`.
#[must_use]
pub fn model_path(dir: &Path) -> Option<PathBuf> {
    let models = dir.join("models");
    let wanted = models.join(MODEL_FILE);
    if wanted.is_file() {
        return Some(wanted);
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(&models)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")))
        .collect();
    (found.len() == 1).then(|| found.remove(0))
}

/// llama.cpp's arguments for `model`: one slot, a batch that holds any input the gateway sends,
/// half the logical processors (about one per physical core) so the computer stays responsive.
#[must_use]
pub fn llama_args(model: &Path) -> Vec<String> {
    let batch = LOCAL_BATCH.to_string();
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| (n.get() / 2).max(1))
        .to_string();
    [
        "-m",
        &model.display().to_string(),
        "--embedding",
        "--pooling",
        "cls",
        "--host",
        "127.0.0.1",
        "--port",
        &LOCAL_PORT.to_string(),
        "-np",
        "1",
        "-t",
        &threads,
        "-c",
        &batch,
        "-b",
        &batch,
        "-ub",
        &batch,
        "--alias",
        crate::EMBED_MODEL,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// The embedding service's `service.toml`, as packaged.
#[must_use]
pub fn service_toml() -> String {
    format!(
        "# Embeddings for OctoAgent's knowledge base and WeKnora (OpenAI-compatible): the cloud's\n\
         # bge-m3 first, this computer's (llama.cpp, started when needed) when the cloud fails.\n\
         name = \"embedding\"\n\
         description = \"bge-m3 embeddings at {url} (cloud first, this computer as fallback)\"\n\
         command = \"octoagent-embed.exe\"\n\
         health = \"{health}\"\n",
        url = crate::EMBED_URL,
        health = crate::EMBED_HEALTH,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_written_once_and_read_back() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(GatewayConfig::load(dir.path()), GatewayConfig::default());
        let cfg = GatewayConfig {
            cloud: Some(CloudUpstream {
                base_url: CLOUD_BASE_URL.into(),
                model: CLOUD_MODEL.into(),
                key_account: "llm/cloud-embed".into(),
                proxy: None,
            }),
        };
        assert!(cfg.save(dir.path()).unwrap_or(false), "written");
        assert!(
            !cfg.save(dir.path()).unwrap_or(true),
            "unchanged: not written again"
        );
        assert_eq!(GatewayConfig::load(dir.path()), cfg);
        let text = std::fs::read_to_string(dir.path().join(GATEWAY_FILE)).unwrap_or_default();
        assert!(!text.contains("sk-"), "no key in the file: {text}");
    }

    #[test]
    fn the_q4_model_is_preferred_and_a_single_other_file_accepted() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let models = dir.path().join("models");
        std::fs::create_dir_all(&models).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(model_path(dir.path()), None);
        std::fs::write(models.join("other.gguf"), b"x").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(model_path(dir.path()), Some(models.join("other.gguf")));
        std::fs::write(models.join(MODEL_FILE), b"x").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(model_path(dir.path()), Some(models.join(MODEL_FILE)));
    }

    #[test]
    fn llama_listens_on_this_computer_with_one_slot() {
        let args = llama_args(Path::new("models/m.gguf")).join(" ");
        assert!(args.contains("--host 127.0.0.1 --port 8091"), "{args}");
        assert!(args.contains("-np 1 -t "), "{args}");
        assert!(args.contains(" -c 2048 -b 2048 -ub 2048"), "{args}");
        assert!(
            args.contains("--pooling cls") && args.contains("--alias bge-m3"),
            "{args}"
        );
    }

    #[test]
    fn the_service_runs_the_gateway() {
        let t = service_toml();
        assert!(t.contains("command = \"octoagent-embed.exe\""), "{t}");
        assert!(t.contains("health = \"http://127.0.0.1:8090/health\""), "{t}");
    }
}
