//! The model registry fetch, with ETag revalidation and an on-disk cache.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::types::registry_models;
use super::{http_client, ModelEnv, ModelManager, RegistryCache};

/// The last registry ETag, in the models dir.
const ETAG_FILE: &str = ".registry_etag";
/// The last registry document, in the models dir.
const CACHE_FILE: &str = ".registry_cache.json";
/// Bound on one registry request.
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(15);

/// The registry cache and ETag as persisted in `dir`; empty when absent or
/// unreadable.
pub(super) fn load_cached(dir: &Path) -> RegistryCache {
    let etag = std::fs::read_to_string(dir.join(ETAG_FILE))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let models = std::fs::read_to_string(dir.join(CACHE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|doc| registry_models(&doc))
        .unwrap_or_default();
    RegistryCache {
        dir: Some(dir.to_path_buf()),
        models,
        etag,
    }
}

impl ModelManager {
    /// Refresh the registry from `vision.registry_url`, revalidating with the
    /// last ETag (a `304` keeps the cached copy). A failed fetch keeps the
    /// cached copy too; a fresh one is persisted with its ETag.
    pub async fn fetch_registry(&self, env: &ModelEnv) {
        if env.registry_url.is_empty() {
            return;
        }
        let etag = self.with_registry(&env.models_dir, |r| r.etag.clone());
        match fetch(&env.registry_url, &etag).await {
            Ok(None) => tracing::debug!("registry_not_modified"),
            Ok(Some((doc, new_etag))) => {
                let models = registry_models(&doc);
                let count = models.len();
                if let Err(e) = persist(&env.models_dir, &doc, new_etag.as_deref()) {
                    tracing::warn!(error = %e, "registry_cache_write_failed");
                }
                self.with_registry(&env.models_dir, |r| {
                    r.models = models;
                    if let Some(tag) = new_etag {
                        r.etag = tag;
                    }
                });
                tracing::info!(models = count, "registry_fetched");
            }
            Err(e) => tracing::warn!(error = %e, "registry_fetch_failed"),
        }
    }
}

/// GET the registry. `Ok(None)` on `304 Not Modified`, else the document and
/// the response's ETag.
async fn fetch(url: &str, etag: &str) -> Result<Option<(Value, Option<String>)>, String> {
    let client = http_client(REGISTRY_TIMEOUT).map_err(|e| e.to_string())?;
    let mut req = client.get(url).timeout(REGISTRY_TIMEOUT);
    if !etag.is_empty() {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let new_etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    let doc: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(Some((doc, new_etag)))
}

fn persist(dir: &Path, doc: &Value, etag: Option<&str>) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if let Some(tag) = etag {
        std::fs::write(dir.join(ETAG_FILE), tag)?;
    }
    let text = serde_json::to_string_pretty(doc).map_err(std::io::Error::other)?;
    std::fs::write(dir.join(CACHE_FILE), text)
}
