//! What one model request resolves against: the vision config and the board.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use ados_config::vision::{hailo_present, rknn_platform};

use crate::types::available_runtimes;

/// The models directory when the config names none.
pub const DEFAULT_MODELS_DIR: &str = "/opt/ados/models/vision";
/// The cache ceiling when the config names none, in MiB.
const DEFAULT_CACHE_MAX_MB: u64 = 500;
/// The model registry when the config names none.
pub const DEFAULT_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/altnautica/ADOSMissionControlGCS/main/public/models/registry.json";
/// Per-host credentials for a private model registry, under the etc dir.
const REGISTRY_AUTH_FILE: &str = "model-registry-auth.json";

/// The models directory: the config's `vision.models_dir`, else the
/// `ADOS_MODELS_DIR` override, else [`DEFAULT_MODELS_DIR`]. The upload route,
/// the detector route and the model cache resolve it the same way, so an
/// uploaded model is the one the list shows.
pub fn models_dir_at(config: &Path) -> PathBuf {
    if let Some(dir) = configured_models_dir(config) {
        return dir;
    }
    PathBuf::from(
        std::env::var("ADOS_MODELS_DIR").unwrap_or_else(|_| DEFAULT_MODELS_DIR.to_string()),
    )
}

/// `vision.models_dir` from the config at `config`; `None` when the file,
/// section or field is absent or blank.
pub fn configured_models_dir(config: &Path) -> Option<PathBuf> {
    let vision = vision_section(config)?;
    let dir = vision.get("models_dir")?.as_str()?.trim();
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

pub(crate) fn vision_section(config: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(config).ok()?;
    let root: Value = serde_norway::from_str(&text).ok()?;
    root.get("vision").cloned()
}

/// The vision config and board identity one request resolves against.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelEnv {
    pub models_dir: PathBuf,
    pub registry_url: String,
    pub cache_max_mb: u64,
    /// `vision.backend`: `auto`, `rknn`, `hailo`, `onnx`, `onnx-cuda`, `mock`.
    pub backend: String,
    pub npu_tops: f64,
    /// A Hailo accelerator is attached.
    pub has_hailo: bool,
    /// The board string the RKNN platform is read from: the SoC, else the
    /// model, else the name.
    pub board: Option<String>,
    /// Board name, SoC and model joined, so a plugin's `board_match` can match
    /// any of them.
    pub board_hint: Option<String>,
    /// `model-registry-auth.json`.
    pub auth_path: PathBuf,
}

impl ModelEnv {
    /// Resolve from the config file, the board sidecar, the etc dir and the
    /// accelerators attached to this machine.
    pub fn load(config: &Path, board_json: &Path, etc_dir: &Path) -> Self {
        let board: Value =
            ados_protocol::sidecar::read_fresh_from(board_json, "board", SystemTime::now())
                .fresh()
                .unwrap_or(Value::Null);
        Self::for_board(config, &board, etc_dir, hailo_present())
    }

    /// Resolve from the config file, a board fingerprint document, the etc dir
    /// and whether a Hailo accelerator is attached.
    pub fn for_board(config: &Path, board: &Value, etc_dir: &Path, has_hailo: bool) -> Self {
        let vision = vision_section(config).unwrap_or(Value::Null);
        let str_of = |key: &str| vision.get(key).and_then(Value::as_str).map(str::to_string);
        let field = |key: &str| {
            board
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let name = field("name");
        let soc = field("soc").filter(|s| s != "unknown");
        let model = field("model");
        let hint: Vec<&str> = [&name, &soc, &model]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        Self {
            models_dir: models_dir_at(config),
            registry_url: str_of("registry_url").unwrap_or_else(|| DEFAULT_REGISTRY_URL.into()),
            cache_max_mb: vision
                .get("models_cache_max_mb")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_CACHE_MAX_MB),
            backend: str_of("backend").unwrap_or_else(|| "auto".into()),
            npu_tops: board
                .get("npu_tops")
                .filter(|v| !v.is_boolean())
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            has_hailo,
            board: soc
                .clone()
                .or_else(|| model.clone())
                .or_else(|| name.clone()),
            board_hint: (!hint.is_empty()).then(|| hint.join(" ")),
            auth_path: etc_dir.join(REGISTRY_AUTH_FILE),
        }
    }

    /// The RKNN platform this board's NPU runs.
    pub fn platform(&self) -> Option<&'static str> {
        rknn_platform(self.board.as_deref().unwrap_or_default())
    }

    /// The runtimes this board runs, most preferred first.
    pub fn runtimes(&self) -> Option<Vec<&'static str>> {
        available_runtimes(&self.backend, self.platform(), self.has_hailo)
    }
}
