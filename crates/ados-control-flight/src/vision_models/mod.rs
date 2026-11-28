//! The vision model cache: the model registry, board-matched downloads, and
//! the models plugins declare by reference.
//!
//! `GET /api/vision/models` lists the registry, the installed files, the
//! operator-uploaded models and the active detector; `POST
//! /api/vision/models/{id}/download` fetches the variant this board runs in
//! the background and `GET /api/vision/models/{id}/status` reports its
//! progress; the plugin lifecycle resolves a plugin's declared models into
//! the same cache. The cache is decoupled from any one autonomy feature.
//!
//! Every read resolves the vision config and the board identity live (see
//! [`ModelEnv`]); the [`ModelManager`] holds only what must outlive a request:
//! the fetched registry and the progress of each download.

mod download;
mod refs;
mod registry;
mod types;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Map, Value};

pub use refs::{resolve_plugin_models, ModelRef, ModelResolution, ResolutionState};
pub use types::{
    available_runtimes, board_family, registry_auth_header, rknn_platform, select_variant,
    sha256_file, variant_fits_platform, CacheUsage, DownloadProgress, DownloadState,
    DownloadStatus, ModelInfo, RegistryModel, VisionModelList,
};

/// The models directory when the config names none.
pub const DEFAULT_MODELS_DIR: &str = "/opt/ados/models/vision";
/// The cache ceiling when the config names none, in MiB.
const DEFAULT_CACHE_MAX_MB: u64 = 500;
/// The model registry when the config names none.
pub const DEFAULT_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/altnautica/ADOSMissionControlGCS/main/public/models/registry.json";
/// The catalog of operator-uploaded models, in the models dir (written by the
/// upload route).
pub const CUSTOM_CATALOG: &str = "custom-catalog.json";
/// Per-host credentials for a private model registry, under the etc dir.
const REGISTRY_AUTH_FILE: &str = "model-registry-auth.json";

/// The model files the installed list shows.
const LISTED_SUFFIXES: [&str; 3] = ["rknn", "tflite", "onnx"];
/// The model files the cache size counts.
const CACHED_SUFFIXES: [&str; 4] = ["rknn", "tflite", "onnx", "hef"];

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

fn vision_section(config: &Path) -> Option<Value> {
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
    /// Resolve from the config file, the board sidecar and the etc dir.
    pub fn load(config: &Path, board_json: &Path, etc_dir: &Path) -> Self {
        let vision = vision_section(config).unwrap_or(Value::Null);
        let str_of = |key: &str| vision.get(key).and_then(Value::as_str).map(str::to_string);
        let board: Value = std::fs::read(board_json)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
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
        rknn_platform(self.board.as_deref())
    }

    /// The runtimes this board runs, most preferred first.
    pub fn runtimes(&self) -> Option<Vec<&'static str>> {
        available_runtimes(&self.backend, self.npu_tops, self.platform())
    }
}

/// One download's record.
#[derive(Debug, Clone, Default)]
struct Download {
    progress: DownloadProgress,
    running: bool,
}

/// The registry as last fetched for one models dir.
#[derive(Debug, Default)]
struct RegistryCache {
    /// The models dir the cache and ETag files were read from.
    dir: Option<PathBuf>,
    models: Vec<ModelInfo>,
    etag: String,
}

#[derive(Default)]
struct Inner {
    registry: Mutex<RegistryCache>,
    downloads: Mutex<HashMap<String, Download>>,
}

/// The state the model routes share. Cheap to clone.
#[derive(Clone, Default)]
pub struct ModelManager {
    inner: Arc<Inner>,
}

/// Why a download did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The same model is already downloading.
    AlreadyRunning,
    /// No variant of the model runs on this board (or the model is unknown).
    NoVariant,
    /// The chosen variant names no download URL.
    NoUrl,
}

impl ModelManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// The registry as last fetched (the on-disk cache until a fetch lands).
    pub fn registry(&self, env: &ModelEnv) -> Vec<ModelInfo> {
        self.with_registry(&env.models_dir, |r| r.models.clone())
    }

    /// The progress of `model_id`'s download (idle when none ran).
    pub fn progress(&self, model_id: &str) -> DownloadProgress {
        self.downloads()
            .get(model_id)
            .map(|d| d.progress.clone())
            .unwrap_or_default()
    }

    /// The `GET /api/vision/models` body: the refreshed registry, the
    /// installed and uploaded models, the active detector and the cache use.
    pub async fn list(&self, env: &ModelEnv, active: Option<String>) -> VisionModelList {
        self.fetch_registry(env).await;
        let registry = self.registry(env);
        VisionModelList {
            active,
            cache: cache_usage(&env.models_dir, env.cache_max_mb),
            custom: list_custom(&env.models_dir),
            installed: list_installed(&env.models_dir, &registry),
            registry: registry.iter().map(ModelInfo::to_wire).collect(),
        }
    }

    /// Whether `model_id` is installed in the models dir.
    pub fn installed(&self, env: &ModelEnv, model_id: &str) -> bool {
        let registry = self.registry(env);
        list_installed(&env.models_dir, &registry)
            .iter()
            .any(|m| m.get("id").and_then(Value::as_str) == Some(model_id))
    }

    /// The variant of `model_id` this board should run.
    pub fn select_variant(&self, env: &ModelEnv, model_id: &str) -> Option<Map<String, Value>> {
        let runtimes = env.runtimes();
        self.with_registry(&env.models_dir, |r| {
            let model = r
                .models
                .iter()
                .find(|m| m.id == model_id && !m.variants.is_empty())?;
            select_variant(model, runtimes.as_deref(), env.platform(), env.npu_tops)
        })
    }

    /// Start downloading the variant of `model_id` this board runs. The
    /// download runs on its own task, past the request that started it; its
    /// progress is read back with [`Self::progress`].
    pub fn start_download(&self, env: &ModelEnv, model_id: &str) -> Result<(), StartError> {
        let running = |downloads: &HashMap<String, Download>| {
            downloads.get(model_id).is_some_and(|d| d.running)
        };
        if running(&self.downloads()) {
            return Err(StartError::AlreadyRunning);
        }
        let variant = self
            .select_variant(env, model_id)
            .ok_or(StartError::NoVariant)?;
        if variant
            .get("url")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(StartError::NoUrl);
        }
        {
            let mut downloads = self.downloads();
            if running(&downloads) {
                return Err(StartError::AlreadyRunning);
            }
            // Downloading from the moment the start is accepted, so a status
            // poll never reads the previous attempt's outcome as this one's.
            downloads.insert(
                model_id.to_string(),
                Download {
                    progress: DownloadProgress {
                        state: DownloadState::Downloading,
                        ..DownloadProgress::default()
                    },
                    running: true,
                },
            );
        }
        let manager = self.clone();
        let env = env.clone();
        let model_id = model_id.to_string();
        tokio::spawn(async move {
            if let Err(e) = download::run(&manager, &env, &model_id, &variant).await {
                tracing::warn!(model = %model_id, error = %e, "model_download_task_failed");
            }
            if let Some(d) = manager.downloads().get_mut(&model_id) {
                d.running = false;
            }
        });
        Ok(())
    }

    fn downloads(&self) -> std::sync::MutexGuard<'_, HashMap<String, Download>> {
        self.inner
            .downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Update `model_id`'s progress in place.
    fn update(&self, model_id: &str, f: impl FnOnce(&mut DownloadProgress)) {
        let mut downloads = self.downloads();
        f(&mut downloads.entry(model_id.to_string()).or_default().progress);
    }

    /// Run `f` on the registry cache of `dir`, loading the on-disk cache and
    /// ETag first when the dir changed.
    fn with_registry<T>(&self, dir: &Path, f: impl FnOnce(&mut RegistryCache) -> T) -> T {
        let mut cache = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cache.dir.as_deref() != Some(dir) {
            *cache = registry::load_cached(dir);
        }
        f(&mut cache)
    }
}

/// The operator-uploaded models, from the custom-model catalog. A missing,
/// unreadable or non-array catalog lists nothing.
pub fn list_custom(dir: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(dir.join(CUSTOM_CATALOG)) else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(entries)) => entries
            .into_iter()
            .filter(|e| e.is_object() && types::truthy(e.get("id")))
            .collect(),
        _ => Vec::new(),
    }
}

/// The id text of a catalog entry's `id`.
fn id_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The file's stem and extension (the last dot splits them, as for a path).
fn stem_and_suffix(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.').filter(|&i| i > 0)?;
    Some((&name[..dot], &name[dot + 1..]))
}

/// The models installed in `dir`: the uploaded-model catalog first (its rich
/// metadata wins the id over a bare file of the same stem), then every model
/// file by name. A file a registry variant names carries that model's `task`
/// and `registry_id`.
pub fn list_installed(dir: &Path, registry: &[ModelInfo]) -> Vec<Value> {
    let mut installed = Vec::new();
    if !dir.is_dir() {
        return installed;
    }
    let mut seen = std::collections::HashSet::new();
    for mut entry in list_custom(dir) {
        let id = entry.get("id").map(id_text).unwrap_or_default();
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("id".into(), Value::String(id.clone()));
            obj.insert("custom".into(), Value::Bool(true));
        }
        installed.push(entry);
        seen.insert(id);
    }
    let mut by_filename: HashMap<&str, &ModelInfo> = HashMap::new();
    for m in registry {
        for v in m.variant_objects() {
            if let Some(f) = v
                .get("filename")
                .and_then(Value::as_str)
                .filter(|f| !f.is_empty())
            {
                by_filename.insert(f, m);
            }
        }
    }
    let mut files: Vec<(String, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = std::fs::metadata(e.path()).ok().filter(|m| m.is_file())?;
            Some((e.file_name().to_string_lossy().into_owned(), meta.len()))
        })
        .collect();
    files.sort();
    for (name, size) in files {
        let Some((stem, suffix)) = stem_and_suffix(&name) else {
            continue;
        };
        if !LISTED_SUFFIXES.contains(&suffix) || seen.contains(stem) {
            continue;
        }
        let mut record = json!({
            "id": stem,
            "filename": name,
            "size_bytes": size,
            "format": suffix,
        });
        if let Some(owner) = by_filename
            .get(name.as_str())
            .filter(|o| !o.task.is_empty())
        {
            record["task"] = Value::String(owner.task.clone());
            record["registry_id"] = Value::String(owner.id.clone());
        }
        seen.insert(stem.to_string());
        installed.push(record);
    }
    installed
}

/// The model cache's size against its ceiling.
pub fn cache_usage(dir: &Path, max_mb: u64) -> CacheUsage {
    let used: u64 = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (_, suffix) = stem_and_suffix(&name)?;
            CACHED_SUFFIXES.contains(&suffix).then_some(())?;
            std::fs::metadata(e.path())
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len())
        })
        .sum();
    let mib = 1024.0 * 1024.0;
    CacheUsage {
        max_bytes: max_mb * 1024 * 1024,
        max_mb,
        used_bytes: used,
        used_mb: (used as f64 / mib * 10.0).round_ties_even() / 10.0,
    }
}

/// The selected detector model id, `vision.detector.model_id` in the config
/// (the detector route writes it); `None` when unset.
pub fn active_detector(config: &Path) -> Option<String> {
    vision_section(config)?
        .get("detector")?
        .get("model_id")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolve and cache the board-appropriate variant of every model a plugin
/// manifest declares (its raw `agent.contributes.vision.models` entries), as
/// the per-model status list the install records. Entries that are not
/// by-reference models are skipped.
pub async fn deliver_manifest_models(env: &ModelEnv, entries: &[Value]) -> Vec<Value> {
    let refs: Vec<ModelRef> = entries.iter().filter_map(ModelRef::from_manifest).collect();
    if refs.is_empty() {
        return Vec::new();
    }
    resolve_plugin_models(env, &refs, true)
        .await
        .iter()
        .map(ModelResolution::to_json)
        .collect()
}

/// The HTTPS client the model fetches use: the bundled webpki roots, redirects
/// followed, a bounded connect and a per-read bound (`read`), never a total
/// one, so a large model is not cut off mid-transfer.
pub(crate) fn http_client(read: Duration) -> reqwest::Result<reqwest::Client> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls accepts the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .connect_timeout(read)
        .read_timeout(read)
        .build()
}
