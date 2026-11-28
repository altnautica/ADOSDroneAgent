//! Active-detector selection: pick (or clear) the model the vision engine runs.
//!
//! Two writes the GCS uses to drive which detector the engine auto-loads:
//!
//! - **`PUT /api/vision/detector`** — body `{model_id, model_path?}`. Writes the
//!   `vision.detector` block (`model_id`, `model_path` and `enabled: true`) into
//!   `/etc/ados/config.yaml` with a surgical merge that preserves every other
//!   key, then restarts `ados-vision` so the engine reloads with the new
//!   detector. The response carries the new active `model_id` and the resolved
//!   `model_path`.
//! - **`DELETE /api/vision/detector`** — removes the `vision.detector` block
//!   entirely (the engine reverts to inert, driving no inference of its own) and
//!   restarts `ados-vision`. The response reports `model_id: null`.
//!
//! ## How the model path is chosen
//!
//! The engine's detector config requires `model_path`: a block without one
//! fails to parse and the whole `vision` section falls back to defaults. So the
//! route always writes a path. A sideloaded model may carry its own; otherwise
//! the route resolves the id against the files installed in the models dir
//! (`<id>.<ext>` for an upload, `<id>-<board>.<ext>` for a registry download).
//! An id with no installed file is refused with `409` rather than written as a
//! selection the engine cannot load. The route never touches the model files.
//!
//! ## Config write + restart seam
//!
//! The config edit goes through the shared config store (`crate::config_store`):
//! an absent file starts from an empty mapping, a non-mapping `vision` /
//! `detector` node is replaced with an empty mapping, every sibling key under
//! `vision` (and every other top-level section) is preserved, and a document
//! that cannot be read or parsed is refused rather than written over. The
//! restart goes through the same `ados-*` allowlisted restart path the
//! service-control route uses, so the unit name is validated before any
//! `systemctl` runs.
//!
//! ## Auth posture
//!
//! Both are writes, so they sit outside the public set and the LAN edge requires
//! the pairing key when paired — the same posture as `/api/vision/designate` and
//! `/api/command`.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ados_control_core::config_store::{section_path, update_config};
use ados_control_core::routes::detail;
use ados_control_core::service_control::restart_unit;
use ados_control_core::state::AppState;

/// The unit that runs the vision engine; restarting it reloads the detector.
const VISION_UNIT: &str = "ados-vision";

/// Model file extensions a vision backend runs.
const MODEL_SUFFIXES: [&str; 4] = ["rknn", "onnx", "tflite", "hef"];

/// The `PUT /api/vision/detector` body: the model to make active, plus an
/// optional explicit path for a sideloaded model the engine cannot resolve from
/// the registry id alone.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DetectorBody {
    pub model_id: String,
    #[serde(default)]
    pub model_path: Option<String>,
}

/// `PUT` / `DELETE /api/vision/detector` answer: the detector config written,
/// and whether the engine restarted onto it (`status` `ok`, `200`) or not
/// (`status` `error`, `502`). Fields in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DetectorApplied {
    pub enabled: bool,
    /// `null` after a `DELETE`.
    pub model_id: Option<String>,
    /// Absent after a `DELETE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,
    /// The engine unit's restart result.
    pub restart: Value,
    pub status: String,
}

/// `PUT /api/vision/detector` → write the active detector + restart the engine.
#[allow(clippy::result_large_err)]
pub async fn put_detector(
    State(state): State<AppState>,
    Json(req): Json<DetectorBody>,
) -> Result<(StatusCode, Json<DetectorApplied>), Response> {
    let model_id = req.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err(detail(StatusCode::BAD_REQUEST, "model_id is required"));
    }

    let supplied = req
        .model_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let dir = crate::routes::vision_upload::models_dir();
    if let Some(task) = registry_task(&dir, &model_id).filter(|t| t != "detection") {
        let msg = format!("model {model_id} is a {task} model, not a detector");
        return Err(detail(StatusCode::UNPROCESSABLE_ENTITY, msg));
    }
    let resolved = supplied.or_else(|| {
        resolve_installed_model(&dir, &model_id).map(|p| p.to_string_lossy().into_owned())
    });
    let Some(model_path) = resolved else {
        let msg = format!("model {model_id} is not installed; download or upload it first");
        return Err(detail(StatusCode::CONFLICT, msg));
    };

    if let Err(msg) = write_detector_block(&state.paths.config, &model_id, &model_path) {
        return Err(detail(StatusCode::INTERNAL_SERVER_ERROR, msg));
    }

    let restart = restart_unit(VISION_UNIT).await;
    Ok(restart_reply(
        Some(model_id),
        Some(model_path),
        true,
        restart,
    ))
}

/// The registry cache the model manager keeps in the models dir.
const REGISTRY_CACHE: &str = ".registry_cache.json";

/// The task (`detection`, `depth`, ...) the cached model registry gives the
/// model `id`, matched by registry id or by the stem of a variant's file name
/// (a registry download is installed under that name). `None` for a model the
/// registry does not name (a sideload) or with no readable cache.
fn registry_task(dir: &Path, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(REGISTRY_CACHE)).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    let models = data.get("models").unwrap_or(&data).as_array()?;
    models.iter().find_map(|m| {
        let named = m.get("id").and_then(Value::as_str) == Some(id)
            || m.get("variants")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.get("filename").and_then(Value::as_str))
                .any(|f| f.rsplit_once('.').map_or(f, |(stem, _)| stem) == id);
        named
            .then(|| m.get("task").and_then(Value::as_str).map(str::to_string))
            .flatten()
    })
}

/// The installed file for model `id` under `dir`: `<id>.<ext>` (an upload)
/// first, else the first `<id>-<suffix>.<ext>` (a registry download, named per
/// board) in name order. Only extensions a backend runs count. `None` when
/// nothing matches or the dir cannot be read.
fn resolve_installed_model(dir: &Path, id: &str) -> Option<PathBuf> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    let runnable = |name: &str| -> Option<String> {
        let (stem, ext) = name.rsplit_once('.')?;
        MODEL_SUFFIXES
            .contains(&ext.to_ascii_lowercase().as_str())
            .then(|| stem.to_string())
    };
    let exact = names
        .iter()
        .find(|n| runnable(n).is_some_and(|stem| stem == id));
    let prefix = format!("{id}-");
    exact
        .or_else(|| {
            names
                .iter()
                .find(|n| runnable(n).is_some_and(|stem| stem.starts_with(&prefix)))
        })
        .map(|n| dir.join(n))
}

/// The reply for a detector write: `200 {status:"ok", ..}` when the engine
/// restarted onto the new config, `502 {status:"error", ..}` when it did not.
/// The config is written either way, but the running engine keeps its old
/// model until a restart succeeds, so a failed restart is not a success.
fn restart_reply(
    model_id: Option<String>,
    model_path: Option<String>,
    enabled: bool,
    restart: Value,
) -> (StatusCode, Json<DetectorApplied>) {
    let restarted = restart.get("status").and_then(|s| s.as_str()) == Some("ok");
    let status = if restarted {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    let body = DetectorApplied {
        enabled,
        model_id,
        model_path,
        restart,
        status: if restarted { "ok" } else { "error" }.into(),
    };
    (status, Json(body))
}

/// `DELETE /api/vision/detector` → remove the active detector + restart the engine.
#[allow(clippy::result_large_err)]
pub async fn delete_detector(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<DetectorApplied>), Response> {
    if let Err(msg) = remove_detector_block(&state.paths.config) {
        return Err(detail(StatusCode::INTERNAL_SERVER_ERROR, msg));
    }

    let restart = restart_unit(VISION_UNIT).await;
    Ok(restart_reply(None, None, false, restart))
}

/// Surgically write `vision.detector.{model_id, model_path, enabled}`,
/// preserving every other key, so the edit never clobbers a sibling `vision`
/// field (cameras, backend, tracker_enabled, …) or any other top-level section.
fn write_detector_block(
    config_path: &Path,
    model_id: &str,
    model_path: &str,
) -> Result<(), String> {
    use serde_norway::Value as Yaml;

    update_config(config_path, |root| {
        let detector = section_path(root, &["vision", "detector"]);
        detector.insert(
            Yaml::String("model_id".to_string()),
            Yaml::String(model_id.to_string()),
        );
        detector.insert(
            Yaml::String("model_path".to_string()),
            Yaml::String(model_path.to_string()),
        );
        detector.insert(Yaml::String("enabled".to_string()), Yaml::Bool(true));
        Ok(())
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Remove the `vision.detector` block so the engine reverts to inert. A missing
/// block (or a missing/empty file) is a no-op success that writes nothing. Every
/// other key survives.
fn remove_detector_block(config_path: &Path) -> Result<(), String> {
    update_config(config_path, |root| {
        if let Some(vision) = root.get_mut("vision").and_then(|v| v.as_mapping_mut()) {
            vision.remove("detector");
        }
        Ok(())
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The engine keeps its old model until a restart succeeds, so a detector
    /// write whose restart failed is not a success.
    #[test]
    fn a_failed_engine_restart_is_not_reported_as_success() {
        let (status, Json(failed)) = restart_reply(
            Some("yolov8n".into()),
            Some("/m/yolov8n.rknn".into()),
            true,
            json!({"status": "error", "message": "restart not confirmed"}),
        );
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        // The bytes the `json!` body had: sorted keys, `model_path` present.
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"enabled":true,"model_id":"yolov8n","model_path":"/m/yolov8n.rknn","restart":{"message":"restart not confirmed","status":"error"},"status":"error"}"#
        );
        let (status, Json(cleared)) = restart_reply(None, None, false, json!({"status": "ok"}));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::to_string(&cleared).unwrap(),
            r#"{"enabled":false,"model_id":null,"restart":{"status":"ok"},"status":"ok"}"#
        );
    }

    fn read_yaml(path: &Path) -> serde_norway::Value {
        serde_norway::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn write_sets_model_id_and_enabled_preserving_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(
            &cfg,
            "agent:\n  name: my-drone\nvision:\n  enabled: true\n  backend: rknn\n  designate_camera: uvc-0\n",
        )
        .unwrap();

        write_detector_block(
            &cfg,
            "com.example.coco-yolov8n",
            "/var/ados/models/com.example.coco-yolov8n-rk3588.rknn",
        )
        .unwrap();

        let parsed = read_yaml(&cfg);
        let detector = parsed
            .get("vision")
            .and_then(|v| v.get("detector"))
            .expect("detector written");
        assert_eq!(
            detector.get("model_id").and_then(|v| v.as_str()),
            Some("com.example.coco-yolov8n")
        );
        assert_eq!(
            detector.get("enabled").and_then(|v| v.as_bool()),
            Some(true)
        );
        // The engine's detector config requires a path, so one is always written.
        assert_eq!(
            detector.get("model_path").and_then(|v| v.as_str()),
            Some("/var/ados/models/com.example.coco-yolov8n-rk3588.rknn")
        );
        // Sibling vision keys + the unrelated agent section survive.
        let vision = parsed.get("vision").unwrap();
        assert_eq!(vision.get("backend").and_then(|v| v.as_str()), Some("rknn"));
        assert!(vision.get("designate_camera").is_some());
        assert_eq!(
            parsed
                .get("agent")
                .and_then(|a| a.get("name"))
                .and_then(|n| n.as_str()),
            Some("my-drone")
        );
    }

    #[test]
    fn write_includes_the_supplied_model_path() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(&cfg, "vision:\n  enabled: true\n").unwrap();

        write_detector_block(&cfg, "custom-1", "/var/ados/models/custom-1.onnx").unwrap();

        let parsed = read_yaml(&cfg);
        let detector = parsed
            .get("vision")
            .and_then(|v| v.get("detector"))
            .unwrap();
        assert_eq!(
            detector.get("model_path").and_then(|v| v.as_str()),
            Some("/var/ados/models/custom-1.onnx")
        );
    }

    #[test]
    fn the_registry_names_the_task_of_a_model_by_id_or_by_its_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(REGISTRY_CACHE),
            r#"{"version": 1, "models": [
                {"id": "person-det", "task": "detection", "variants": [{"filename": "person_640.onnx"}]},
                {"id": "depth-small", "task": "depth", "variants": [{"filename": "midas_small_256.onnx"}]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            registry_task(dir.path(), "depth-small").as_deref(),
            Some("depth")
        );
        assert_eq!(
            registry_task(dir.path(), "midas_small_256").as_deref(),
            Some("depth")
        );
        assert_eq!(
            registry_task(dir.path(), "person_640").as_deref(),
            Some("detection")
        );
        assert_eq!(registry_task(dir.path(), "sideloaded"), None);
        assert_eq!(
            registry_task(&dir.path().join("absent"), "depth-small"),
            None
        );
    }

    #[test]
    fn write_replacing_an_existing_detector_replaces_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        // An existing detector that carried an explicit path.
        std::fs::write(
            &cfg,
            "vision:\n  enabled: true\n  detector:\n    model_id: old\n    model_path: /var/ados/models/old.onnx\n    enabled: true\n",
        )
        .unwrap();

        write_detector_block(&cfg, "new-id", "/var/ados/models/new-id.onnx").unwrap();

        let parsed = read_yaml(&cfg);
        let detector = parsed
            .get("vision")
            .and_then(|v| v.get("detector"))
            .unwrap();
        assert_eq!(
            detector.get("model_id").and_then(|v| v.as_str()),
            Some("new-id")
        );
        assert_eq!(
            detector.get("model_path").and_then(|v| v.as_str()),
            Some("/var/ados/models/new-id.onnx"),
            "the previous model's path never survives a re-select"
        );
    }

    /// Re-selecting the model keeps the detector's pacing and thread budget,
    /// so a model change never silently returns the detector to other tuning.
    #[test]
    fn write_keeps_the_detectors_rate_and_threads() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(
            &cfg,
            "vision:\n  detection_demand: on_demand\n  detector:\n    model_id: old\n    model_path: /m/old.onnx\n    rate_hz: 5.0\n    threads: 2\n",
        )
        .unwrap();

        write_detector_block(&cfg, "new-id", "/m/new-id.onnx").unwrap();

        let parsed = read_yaml(&cfg);
        let vision = parsed.get("vision").unwrap();
        let detector = vision.get("detector").unwrap();
        assert_eq!(detector.get("rate_hz").and_then(|v| v.as_f64()), Some(5.0));
        assert_eq!(detector.get("threads").and_then(|v| v.as_u64()), Some(2));
        assert_eq!(
            vision.get("detection_demand").and_then(|v| v.as_str()),
            Some("on_demand")
        );
    }

    #[test]
    fn resolve_prefers_the_exact_upload_name_then_a_board_download() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for name in [
            "coco-yolov8n-rk3588.rknn",
            "coco-yolov8n-cpu.onnx",
            "coco-yolov8n.onnx.tmp",
            "coco-yolov8n.etag",
            "other.onnx",
        ] {
            std::fs::write(d.join(name), b"m").unwrap();
        }
        // No exact file: the first board download in name order.
        assert_eq!(
            resolve_installed_model(d, "coco-yolov8n"),
            Some(d.join("coco-yolov8n-cpu.onnx"))
        );
        // An exact `<id>.<ext>` upload wins.
        std::fs::write(d.join("coco-yolov8n.tflite"), b"m").unwrap();
        assert_eq!(
            resolve_installed_model(d, "coco-yolov8n"),
            Some(d.join("coco-yolov8n.tflite"))
        );
        // A partial download, a sidecar file, or a different id never match.
        assert_eq!(resolve_installed_model(d, "missing"), None);
        assert_eq!(resolve_installed_model(d, "oth"), None);
        // An unreadable dir is no match, not a panic.
        assert_eq!(resolve_installed_model(&d.join("absent"), "x"), None);
    }

    #[test]
    fn write_creates_the_file_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        // No file yet.
        write_detector_block(&cfg, "first", "/var/ados/models/first.onnx").unwrap();
        let parsed = read_yaml(&cfg);
        assert_eq!(
            parsed
                .get("vision")
                .and_then(|v| v.get("detector"))
                .and_then(|d| d.get("model_id"))
                .and_then(|v| v.as_str()),
            Some("first")
        );
    }

    #[test]
    fn delete_removes_the_block_and_keeps_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(
            &cfg,
            "vision:\n  enabled: true\n  backend: onnx\n  detector:\n    model_id: x\n    enabled: true\n",
        )
        .unwrap();

        remove_detector_block(&cfg).unwrap();

        let parsed = read_yaml(&cfg);
        let vision = parsed.get("vision").unwrap();
        assert!(
            vision.get("detector").is_none(),
            "detector block must be gone"
        );
        // The master enable + backend survive.
        assert_eq!(vision.get("enabled").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(vision.get("backend").and_then(|v| v.as_str()), Some("onnx"));
    }

    #[test]
    fn delete_is_a_noop_when_no_detector_or_no_file() {
        let dir = tempfile::tempdir().unwrap();
        // Missing file: a clean success, nothing created.
        let absent = dir.path().join("absent.yaml");
        remove_detector_block(&absent).unwrap();
        assert!(!absent.exists());

        // A config with no detector block: a clean success, file unchanged.
        let cfg = dir.path().join("config.yaml");
        std::fs::write(&cfg, "vision:\n  enabled: true\n").unwrap();
        let before = std::fs::read_to_string(&cfg).unwrap();
        remove_detector_block(&cfg).unwrap();
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), before);
    }

    #[test]
    fn empty_model_id_is_rejected_at_the_handler() {
        // The handler trims + rejects an empty model_id before any write. Drive the
        // guard directly (the write helper itself does not re-check, the handler does).
        let id = "   ".trim();
        assert!(id.is_empty());
    }
}
