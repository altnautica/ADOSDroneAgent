//! The vision model cache: the model registry, board-matched downloads, the
//! models plugins declare by reference, and the detector selection.
//!
//! `GET /api/vision/models` lists the registry, the installed files, the
//! operator-uploaded models and the active detector; `POST
//! /api/vision/models/{id}/download` fetches the variant this board runs in
//! the background and `GET /api/vision/models/{id}/status` reports its
//! progress; the plugin lifecycle resolves a plugin's declared models into
//! the same cache. `PUT /api/vision/detector` and the installer select a
//! detector through [`select_detector`], so both write the same config. The
//! cache is decoupled from any one autonomy feature.
//!
//! Every read resolves the vision config and the board identity live (see
//! [`ModelEnv`]); the [`ModelManager`] holds only what must outlive a request:
//! the fetched registry and the progress of each download.

mod download;
mod env;
mod refs;
mod registry;
mod select;
mod types;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Map, Value};

use env::vision_section;

pub use env::{
    configured_models_dir, models_dir_at, ModelEnv, DEFAULT_MODELS_DIR, DEFAULT_REGISTRY_URL,
};
pub use refs::{resolve_plugin_models, ModelRef, ModelResolution, ResolutionState};
pub use select::{enable_vision, select_detector, DetectorChoice, SelectError, Selected};
pub use types::{
    available_runtimes, board_family, registry_auth_header, select_variant, sha256_file,
    variant_fits_platform, CacheUsage, DownloadProgress, DownloadState, DownloadStatus, ModelInfo,
    RegistryModel, VisionModelList,
};

/// The catalog of operator-uploaded models, in the models dir (written by the
/// upload route).
pub const CUSTOM_CATALOG: &str = "custom-catalog.json";

/// The model files the installed list shows.
const LISTED_SUFFIXES: [&str; 3] = ["rknn", "tflite", "onnx"];
/// The model files the cache size counts.
const CACHED_SUFFIXES: [&str; 4] = ["rknn", "tflite", "onnx", "hef"];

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

    /// Whether `model_id` (a registry id, an upload's id or a file's stem) is
    /// installed in the models dir as a file this board runs.
    pub fn installed(&self, env: &ModelEnv, model_id: &str) -> bool {
        select::resolve(env, &self.registry(env), model_id).is_some()
    }

    /// The model to provision for `task` on a fresh board, by id.
    ///
    /// A candidate is a model of that task with a downloadable variant this
    /// board runs that is not for benchmarks only. It is recommended when the
    /// registry marks it `recommended`, or lists the runtime of its variant
    /// here in `recommended_for`: the NPU default may be a larger model than
    /// the CPU default, which must stay real-time. Among the recommended ones
    /// the board's most preferred runtime wins (the first listed on a tie),
    /// else the first candidate.
    pub fn recommended(&self, env: &ModelEnv, task: &str) -> Option<String> {
        let runtimes = env.runtimes().unwrap_or_default();
        let registry = self.registry(env);
        let candidates: Vec<(&ModelInfo, String)> = registry
            .iter()
            .filter(|m| m.task.eq_ignore_ascii_case(task) && !m.benchmark_only)
            .filter_map(|m| {
                let v = self.select_variant(env, &m.id)?;
                let text = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default();
                (!text("url").is_empty()).then(|| (m, text("runtime").to_string()))
            })
            .collect();
        candidates
            .iter()
            .filter(|(m, rt)| m.recommended || m.recommended_for.contains(rt))
            .min_by_key(|(_, rt)| {
                runtimes
                    .iter()
                    .position(|r| r == rt)
                    .unwrap_or(runtimes.len())
            })
            .or(candidates.first())
            .map(|(m, _)| m.id.clone())
    }

    /// Download the variant of `model_id` this board runs and wait for it. A
    /// file already there with the variant's pinned digest is kept.
    pub async fn fetch(&self, env: &ModelEnv, model_id: &str) -> Result<(), String> {
        let variant = self
            .select_variant(env, model_id)
            .ok_or_else(|| format!("no variant of {model_id} runs on this board"))?;
        if download::is_current(env, model_id, &variant).await {
            return Ok(());
        }
        download::run(self, env, model_id, &variant).await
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
