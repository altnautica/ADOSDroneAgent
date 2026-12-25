use std::sync::Arc;

use axum::body::to_bytes;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::*;

fn state_in(dir: &std::path::Path) -> VisionModelsState {
    use ados_control_core::auth::PairingState;
    use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
    use ados_control_core::state::{NodePaths, PairingPaths};
    let pairing_paths = PairingPaths {
        config: dir.join("config.yaml"),
        pairing_json: dir.join("pairing.json"),
        wfb_key_dir: dir.join("wfb"),
        bind_state: dir.join("bind-state.json"),
        profile_conf: dir.join("profile.conf"),
        mesh_role: dir.join("mesh-role"),
        relay_secret: dir.join("relay-peer-secret"),
    };
    let app = AppState::new(
        Arc::new(PairingState::with_path(dir.join("pairing.json"))),
        StateIpcClient::disconnected(),
        MavlinkIpcClient::new(dir.join("mavlink.sock")),
        LogdQueryClient::new(dir.join("absent-logd.sock")),
        dir.join("board.json"),
        pairing_paths,
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            dir.join("dashboard-pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            dir.join("mcp-token.json"),
        )),
    )
    .with_node_paths(NodePaths {
        config: dir.join("config.yaml"),
        run_dir: dir.join("run"),
        etc_dir: dir.join("etc"),
        var_dir: dir.join("var"),
    });
    VisionModelsState {
        app,
        models: ModelManager::new(),
    }
}

async fn body_of(r: Response) -> (StatusCode, Value) {
    let status = r.status();
    let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_list_shows_the_active_detector_and_the_installed_files() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("yolo.onnx"), b"abc").unwrap();
    std::fs::write(
        dir.path().join("config.yaml"),
        format!(
            "vision:\n  models_dir: {}\n  registry_url: \"\"\n  detector:\n    model_id: yolo\n",
            models.display()
        ),
    )
    .unwrap();
    let s = state_in(dir.path());
    let body = serde_json::to_value(list_models(State(s.clone())).await.0).unwrap();
    assert_eq!(body["active"], "yolo");
    assert_eq!(body["registry"], serde_json::json!([]));
    assert_eq!(body["installed"][0]["id"], "yolo");
    assert_eq!(body["cache"]["used_bytes"], 3);

    let status =
        serde_json::to_value(model_status(State(s.clone()), Path("yolo".into())).await.0).unwrap();
    assert_eq!(status["installed"], true);
    assert_eq!(status["download"]["state"], "idle");

    let (code, err) = body_of(
        download_model(State(s), Path("absent".into()))
            .await
            .into_response(),
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    assert_eq!(err["detail"], "No suitable variant found for model: absent");
}

/// The typed bodies serialize byte for byte as the `json!` bodies the routes
/// built before (sorted keys).
#[test]
fn the_typed_bodies_match_the_untyped_bodies() {
    use ados_vision_models::{CacheUsage, DownloadProgress, DownloadState, ModelInfo};
    use serde_json::json;

    let progress = DownloadProgress {
        state: DownloadState::Failed,
        bytes_downloaded: 1,
        total_bytes: 3,
        speed_bps: 2.5,
        eta_seconds: 3.5,
        error: Some("http 404".into()),
    };
    let status = ModelStatus {
        download: progress.to_wire(),
        installed: false,
    };
    assert_eq!(
        serde_json::to_string(&status).unwrap(),
        json!({
            "installed": false,
            "download": {"state": "failed", "percent": 33.3, "bytes_downloaded": 1u64,
                         "total_bytes": 3u64, "speed_bps": 2i64, "eta_seconds": 4i64,
                         "error": "http 404"},
        })
        .to_string()
    );
    let info = ModelInfo::from_registry(&json!({
        "id": "yolo", "name": "YOLO", "task": "detection", "recommended": true,
        "recommended_for": ["onnx"], "variants": [{"filename": "yolo.onnx", "a": 1}],
    }));
    let list = VisionModelList {
        active: None,
        cache: CacheUsage {
            max_bytes: 1024 * 1024,
            max_mb: 1,
            used_bytes: 10,
            used_mb: 0.0,
        },
        custom: vec![json!({"id": "mine", "classes": ["cat"]})],
        installed: vec![json!({"id": "yolo", "filename": "yolo.onnx", "size_bytes": 3})],
        registry: vec![info.to_wire()],
    };
    assert_eq!(
        serde_json::to_string(&list).unwrap(),
        json!({
            "registry": [{"id": "yolo", "name": "YOLO", "description": "", "task": "detection",
                          "variants": [{"filename": "yolo.onnx", "a": 1}], "recommended": true,
                          "recommended_for": ["onnx"], "benchmark_only": false}],
            "installed": [{"id": "yolo", "filename": "yolo.onnx", "size_bytes": 3}],
            "custom": [{"id": "mine", "classes": ["cat"]}],
            "active": null,
            "cache": {"used_bytes": 10u64, "max_bytes": 1048576u64, "used_mb": 0.0, "max_mb": 1u64},
        })
        .to_string()
    );
    let started = ModelDownloadStarted {
        model_id: "yolo".into(),
        status: "started",
        status_url: "/api/vision/models/yolo/status".into(),
    };
    assert_eq!(
        serde_json::to_string(&started).unwrap(),
        json!({"status": "started", "model_id": "yolo",
               "status_url": "/api/vision/models/yolo/status"})
        .to_string()
    );
}
