//! Active-detector selection: pick (or clear) the model the vision engine runs.
//!
//! Two writes the GCS uses to drive which detector the engine auto-loads:
//!
//! - **`PUT /api/vision/detector`** — body `{model_id, model_path?}`. Resolves
//!   the id to an installed model file, writes the `vision.detector` block (the
//!   id, the path, and the head, input size and labels the registry or the
//!   upload catalog names) and turns vision on in `/etc/ados/config.yaml`, then
//!   restarts `ados-vision` so the engine reloads with the new detector. The
//!   response carries the new active `model_id` and the resolved `model_path`.
//! - **`DELETE /api/vision/detector`** — removes the `vision.detector` block
//!   entirely (the engine reverts to inert, driving no inference of its own) and
//!   restarts `ados-vision`. The response reports `model_id: null`.
//!
//! ## How the model is chosen
//!
//! [`ados_vision_models::select_detector`] resolves the id and writes the
//! config, the same way the installer does on a fresh node. An id with no
//! installed file is refused with `409` rather than written as a selection the
//! engine cannot load. The route never touches the model files.
//!
//! ## Config write + restart seam
//!
//! The config edit goes through the shared config store (`ados_config::store`):
//! every sibling key under `vision` (and every other top-level section) is
//! preserved, and a document that cannot be read or parsed is refused rather
//! than written over. The restart goes through the same `ados-*` allowlisted
//! restart path the service-control route uses, so the unit name is validated
//! before any `systemctl` runs. When the selection turned on the frame tap the
//! engine reads the flight camera from, the video service restarts first.
//!
//! ## Auth posture
//!
//! Both are writes, so they sit outside the public set and the LAN edge requires
//! the pairing key when paired — the same posture as `/api/vision/designate` and
//! `/api/command`.

use std::path::Path;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ados_config::store::update_config;
use ados_control_core::routes::detail;
use ados_control_core::service_control::restart_unit;
use ados_control_core::state::AppState;
use ados_vision_models::{select_detector, ModelEnv, ModelManager, SelectError, Selected};

/// The unit that runs the vision engine; restarting it reloads the detector.
const VISION_UNIT: &str = "ados-vision";
/// The unit that serves the engine's frame tap.
const VIDEO_UNIT: &str = "ados-video";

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
    let selected = select(&state, &req).map_err(|(code, msg)| detail(code, msg))?;
    let mut restart = Value::Null;
    if selected.tap_enabled {
        restart = restart_unit(VIDEO_UNIT).await;
    }
    if !selected.tap_enabled || restarted(&restart) {
        restart = restart_unit(VISION_UNIT).await;
    }
    Ok(restart_reply(
        Some(selected.choice.model_id),
        Some(selected.choice.model_path),
        true,
        restart,
    ))
}

/// Resolve and write the requested detector, or the refusal.
fn select(state: &AppState, req: &DetectorBody) -> Result<Selected, (StatusCode, String)> {
    let model_id = req.model_id.trim();
    if model_id.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "model_id is required".into()));
    }
    let supplied = req
        .model_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let config = &state.paths.config;
    let env = ModelEnv::load(config, &state.board_path, &state.paths.etc_dir);
    // The registry the model routes last fetched, from its cache on disk.
    let registry = ModelManager::new().registry(&env);
    select_detector(&env, &registry, config, model_id, supplied).map_err(|e| match e {
        SelectError::NotADetector(task) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("model {model_id} is a {task} model, not a detector"),
        ),
        SelectError::NotInstalled => (
            StatusCode::CONFLICT,
            format!("model {model_id} is not installed; download or upload it first"),
        ),
        SelectError::Config(msg) => (StatusCode::INTERNAL_SERVER_ERROR, msg),
    })
}

/// Whether a unit's restart result says it restarted.
fn restarted(restart: &Value) -> bool {
    restart.get("status").and_then(Value::as_str) == Some("ok")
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
    let ok = restarted(&restart);
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    let body = DetectorApplied {
        enabled,
        model_id,
        model_path,
        restart,
        status: if ok { "ok" } else { "error" }.into(),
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
    fn delete_removes_the_block_and_keeps_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(
            &cfg,
            "vision:\n  enabled: true\n  backend: onnx\n  detector:\n    model_id: x\n    model_path: /m/x.onnx\n",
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
}
