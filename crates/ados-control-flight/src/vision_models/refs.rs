//! By-reference model delivery for plugins.
//!
//! A plugin declares per-board model references `{id, runtime, board_match,
//! sha256, source}`; the agent board-matches, checks the cache by the pinned
//! digest, fetches and verifies, and reports `needs_model` with a reason
//! rather than coming up half-armed. The plugin names what and from where;
//! the agent makes it so.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use super::types::{board_family, registry_auth_header, sha256_file};
use super::{http_client, ModelEnv};

/// Bound on connecting and on each read of a by-reference fetch.
const FETCH_READ_TIMEOUT: Duration = Duration::from_secs(300);

/// One `agent.contributes.vision.models[]` entry of a plugin manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    pub id: String,
    /// `onnx`, `rknn`, `hailo`, `tflite`, `pytorch`.
    pub runtime: String,
    /// The board family this variant targets (`rk3588`, `orin`, `generic`).
    pub board_match: String,
    /// The pinned digest the fetched model is verified against.
    pub sha256: Option<String>,
    /// Where to fetch it from; `None` for a bundled or cache-only model.
    pub source: Option<String>,
    /// The in-archive path of a bundled model.
    pub path: Option<String>,
}

impl ModelRef {
    /// The typed view of one manifest entry: an object with a non-empty `id`
    /// and `runtime` (other entries are not by-reference models). Strings are
    /// trimmed; `board_match` defaults to `generic`.
    pub fn from_manifest(entry: &Value) -> Option<Self> {
        let text = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            id: text("id")?,
            runtime: text("runtime")?,
            board_match: text("board_match").unwrap_or_else(|| "generic".into()),
            sha256: text("sha256"),
            source: text("source"),
            path: text("path"),
        })
    }
}

/// How a plugin's model resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionState {
    /// A verified model file is at `path`.
    Resolved,
    /// Not cached and not fetchable: the operator sideloads it (`reason`).
    NeedsModel,
    /// Fetched, but its sha256 is not the pinned digest.
    VerifyFailed,
}

impl ResolutionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::NeedsModel => "needs_model",
            Self::VerifyFailed => "verify_failed",
        }
    }
}

/// One model's delivery outcome, the entry the heartbeat's model status shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelResolution {
    pub state: ResolutionState,
    pub model_id: String,
    pub runtime: Option<String>,
    pub path: Option<String>,
    pub reason: Option<String>,
}

impl ModelResolution {
    fn new(state: ResolutionState, r: &ModelRef) -> Self {
        Self {
            state,
            model_id: r.id.clone(),
            runtime: Some(r.runtime.clone()),
            path: None,
            reason: None,
        }
    }

    fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn to_json(&self) -> Value {
        json!({
            "state": self.state.as_str(),
            "model_id": self.model_id,
            "runtime": self.runtime,
            "path": self.path,
            "reason": self.reason,
        })
    }
}

/// The variant whose `board_match` fits the board, else the `generic` one,
/// else the first.
pub fn select_ref_for_board<'a>(
    refs: &[&'a ModelRef],
    board: Option<&str>,
) -> Option<&'a ModelRef> {
    let family = board_family(board);
    let matches = |r: &&&ModelRef, want: &str| r.board_match.to_lowercase() == want;
    refs.iter()
        .find(|r| matches(r, family))
        .or_else(|| refs.iter().find(|r| matches(r, "generic")))
        .or_else(|| refs.first())
        .copied()
}

/// A cached file whose sha256 is the pinned digest (a verified cache hit).
fn cached_ref_path(dir: &Path, r: &ModelRef) -> Option<PathBuf> {
    let want = r.sha256.as_deref()?.to_lowercase();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&r.id))
        })
        .find(|p| sha256_file(p).is_ok_and(|got| got == want))
}

/// The cache file extension of a runtime's model.
fn suffix_for(runtime: &str) -> &'static str {
    match runtime {
        "rknn" => ".rknn",
        "tflite" => ".tflite",
        "pytorch" => ".pt",
        "hailo" => ".hef",
        _ => ".onnx",
    }
}

/// Fetch a by-reference model from its source into the cache, with the
/// host's registry credential when one is configured.
async fn fetch_ref(env: &ModelEnv, r: &ModelRef) -> Result<PathBuf, String> {
    let source = r.source.as_deref().ok_or("model ref has no source")?;
    let dir = &env.models_dir;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| e.to_string())?;
    let dest = dir.join(format!(
        "{}-{}{}",
        r.id,
        r.board_match,
        suffix_for(&r.runtime)
    ));
    let mut tmp = dest.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let client = http_client(FETCH_READ_TIMEOUT).map_err(|e| e.to_string())?;
    let mut req = client.get(source);
    if let Some((name, value)) = registry_auth_header(source, &env.auth_path) {
        req = req.header(name, value);
    }
    let mut resp = req
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| e.to_string())?;
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    tokio::fs::rename(&tmp, &dest)
        .await
        .map_err(|e| e.to_string())?;
    Ok(dest)
}

async fn hash_off_loop(path: PathBuf) -> Option<String> {
    tokio::task::spawn_blocking(move || sha256_file(&path).ok())
        .await
        .ok()
        .flatten()
}

/// Resolve one model's variants: board-match select, then a bundled path, a
/// verified cache hit, or a fetch verified against the pinned digest; else
/// `needs_model` with the reason.
async fn resolve_model_ref(
    env: &ModelEnv,
    refs: &[&ModelRef],
    allow_fetch: bool,
) -> ModelResolution {
    let Some(r) = select_ref_for_board(refs, env.board_hint.as_deref()) else {
        return ModelResolution {
            state: ResolutionState::NeedsModel,
            model_id: "?".into(),
            runtime: None,
            path: None,
            reason: Some("no model variant declared".into()),
        };
    };
    if let (Some(path), None) = (&r.path, &r.source) {
        return ModelResolution::new(ResolutionState::Resolved, r).path(path.clone());
    }
    let dir = env.models_dir.clone();
    let owned = r.clone();
    let cached = tokio::task::spawn_blocking(move || cached_ref_path(&dir, &owned))
        .await
        .ok()
        .flatten();
    if let Some(cached) = cached {
        return ModelResolution::new(ResolutionState::Resolved, r)
            .path(cached.to_string_lossy().into_owned());
    }
    if r.source.is_none() || !allow_fetch {
        return ModelResolution::new(ResolutionState::NeedsModel, r).reason(format!(
            "{} ({}/{}) not cached; sideload or provide a reachable source",
            r.id, r.board_match, r.runtime
        ));
    }
    let path = match fetch_ref(env, r).await {
        Ok(p) => p,
        Err(e) => {
            return ModelResolution::new(ResolutionState::NeedsModel, r)
                .reason(format!("fetch failed: {e}"))
        }
    };
    if let Some(want) = &r.sha256 {
        if hash_off_loop(path.clone()).await.as_deref() != Some(want.to_lowercase().as_str()) {
            let _ = tokio::fs::remove_file(&path).await;
            return ModelResolution::new(ResolutionState::VerifyFailed, r)
                .reason("fetched model sha256 does not match the pinned digest");
        }
    }
    ModelResolution::new(ResolutionState::Resolved, r).path(path.to_string_lossy().into_owned())
}

/// Resolve every distinct model a plugin declares, one resolution per model
/// id in declaration order, each to its board-appropriate variant.
pub async fn resolve_plugin_models(
    env: &ModelEnv,
    refs: &[ModelRef],
    allow_fetch: bool,
) -> Vec<ModelResolution> {
    let mut order: Vec<&str> = Vec::new();
    for r in refs {
        if !order.contains(&r.id.as_str()) {
            order.push(&r.id);
        }
    }
    let mut out = Vec::with_capacity(order.len());
    for id in order {
        let group: Vec<&ModelRef> = refs.iter().filter(|r| r.id == id).collect();
        out.push(resolve_model_ref(env, &group, allow_fetch).await);
    }
    out
}
