//! One registry model download: resumable, progress-reporting, digest-checked.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;

use super::types::{sha256_file, DownloadProgress, DownloadState};
use super::{http_client, ModelEnv, ModelManager};

/// Bound on connecting and on each read of a model download.
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(300);
/// How often the speed and ETA are recomputed.
const RATE_WINDOW: Duration = Duration::from_millis(500);

/// Whether a registry `filename` names one file directly in the models dir.
fn plain_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\\')
}

/// The file a variant of `model_id` is stored under.
fn variant_filename(model_id: &str, variant: &Map<String, Value>) -> String {
    variant
        .get("filename")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{model_id}.rknn"))
}

/// The variant's pinned digest, lowercase; `None` when it declares none.
fn pinned_sha256(variant: &Map<String, Value>) -> Option<String> {
    variant
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

/// The digest of `path`, off the runtime: hashing a model is seconds of CPU
/// and disk on an SBC.
async fn hash(path: &Path) -> Result<String, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || sha256_file(&path))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()))
}

/// Whether the variant's file is in the models dir with its pinned digest.
pub(super) async fn is_current(
    env: &ModelEnv,
    model_id: &str,
    variant: &Map<String, Value>,
) -> bool {
    let filename = variant_filename(model_id, variant);
    match pinned_sha256(variant) {
        Some(want) if plain_file_name(&filename) => {
            hash(&env.models_dir.join(filename)).await == Ok(want)
        }
        _ => false,
    }
}

/// Download `variant` of `model_id` into the models dir, resuming a partial
/// `.tmp` file with an HTTP range (validated by the saved ETag), recording
/// progress as it goes, and verifying the variant's pinned `sha256` when it
/// declares one (a mismatch deletes the file and fails the download).
pub(super) async fn run(
    manager: &ModelManager,
    env: &ModelEnv,
    model_id: &str,
    variant: &Map<String, Value>,
) -> Result<(), String> {
    let url = variant
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let total = variant
        .get("size_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let filename = variant_filename(model_id, variant);
    let fail = |error: String| {
        tracing::error!(model = %model_id, error = %error, "model_download_failed");
        manager.update(model_id, |p| {
            p.state = DownloadState::Failed;
            p.error = Some(error.clone());
        });
        error
    };
    if !plain_file_name(&filename) {
        return Err(fail(format!(
            "variant filename {filename:?} is not a plain file name"
        )));
    }
    let dir = &env.models_dir;
    let final_file = dir.join(&filename);
    let tmp_file = dir.join(format!("{filename}.tmp"));
    let etag_file = dir.join(format!("{filename}.etag"));
    if let Err(e) = tokio::fs::create_dir_all(dir).await {
        return Err(fail(e.to_string()));
    }
    let existing = tokio::fs::metadata(&tmp_file)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    manager.update(model_id, |p| {
        *p = DownloadProgress {
            state: DownloadState::Downloading,
            bytes_downloaded: existing,
            total_bytes: total,
            ..DownloadProgress::default()
        }
    });
    tracing::info!(model = %model_id, url = %url, resume_from = existing, total, "model_download_start");

    if let Err(e) = fetch(manager, model_id, &url, existing, &tmp_file, &etag_file).await {
        return Err(fail(e));
    }
    if let Err(e) = tokio::fs::rename(&tmp_file, &final_file).await {
        return Err(fail(e.to_string()));
    }
    let _ = tokio::fs::remove_file(&etag_file).await;

    if let Some(want) = pinned_sha256(variant) {
        let got = hash(&final_file).await;
        if got.as_deref() != Ok(want.as_str()) {
            let _ = tokio::fs::remove_file(&final_file).await;
            manager.update(model_id, |p| {
                p.state = DownloadState::Failed;
                p.error = Some("sha256 mismatch".into());
            });
            tracing::error!(model = %model_id, expected = %want, actual = ?got, "model_download_sha256_mismatch");
            return Err(format!(
                "downloaded model sha256 does not match the pinned digest for {model_id}"
            ));
        }
    }
    manager.update(model_id, |p| {
        p.state = DownloadState::Completed;
        p.speed_bps = 0.0;
        p.eta_seconds = 0.0;
    });
    tracing::info!(model = %model_id, path = %final_file.display(), "model_download_complete");
    Ok(())
}

/// Stream `url` into `tmp_file`, appending when the server honours the range
/// from `existing` bytes, restarting when it answers the whole file.
async fn fetch(
    manager: &ModelManager,
    model_id: &str,
    url: &str,
    existing: u64,
    tmp_file: &Path,
    etag_file: &Path,
) -> Result<(), String> {
    let client = http_client(DOWNLOAD_READ_TIMEOUT).map_err(|e| e.to_string())?;
    let mut req = client.get(url);
    if existing > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={existing}-"));
        if let Ok(saved) = tokio::fs::read_to_string(etag_file).await {
            let saved = saved.trim();
            if !saved.is_empty() {
                req = req.header(reqwest::header::IF_RANGE, saved);
            }
        }
    }
    let mut resp = req
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let mut resume = existing;
    if existing > 0 && resp.status() == reqwest::StatusCode::OK {
        tracing::warn!(model = %model_id, "model_download_resume_invalidated: server returned 200, restarting download");
        resume = 0;
        manager.update(model_id, |p| p.bytes_downloaded = 0);
    }
    let validator = [reqwest::header::ETAG, reqwest::header::LAST_MODIFIED]
        .iter()
        .find_map(|h| resp.headers().get(h).and_then(|v| v.to_str().ok()))
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(v) = validator {
        tokio::fs::write(etag_file, v)
            .await
            .map_err(|e| e.to_string())?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resume > 0)
        .truncate(resume == 0)
        .open(tmp_file)
        .await
        .map_err(|e| e.to_string())?;
    let mut last_at = Instant::now();
    let mut last_bytes = resume;
    let mut downloaded = resume;
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        downloaded += chunk.len() as u64;
        let elapsed = last_at.elapsed();
        let rate = (elapsed >= RATE_WINDOW).then(|| {
            let speed = (downloaded - last_bytes) as f64 / elapsed.as_secs_f64();
            last_at = Instant::now();
            last_bytes = downloaded;
            speed
        });
        manager.update(model_id, |p| {
            p.bytes_downloaded = downloaded;
            if let Some(speed) = rate {
                p.speed_bps = speed;
                if speed > 0.0 {
                    p.eta_seconds = (p.total_bytes as f64 - downloaded as f64) / speed;
                }
            }
        });
    }
    file.flush().await.map_err(|e| e.to_string())?;
    Ok(())
}
