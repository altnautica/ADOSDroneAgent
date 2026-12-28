//! From the model registry to a running detector's configuration: fetch the
//! registry, download the variant a stock board runs, select it, and load the
//! config the way the vision engine does.

use std::path::Path;
use std::time::Duration;

use ados_protocol::framebus::DetectionHead;
use ados_vision_engine::config::VisionConfig;
use ados_vision_models::{select_detector, DownloadState, ModelEnv, ModelManager};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

const NPU_MODEL: &[u8] = b"npu-model-bytes";
const CPU_MODEL: &[u8] = b"cpu-model-bytes";

/// A registry shaped like the published one, its files served beside it.
async fn registry_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let doc: Value = json!({"version": 1, "models": [
        {"id": "person_tiny", "task": "detection", "recommended_for": ["onnx"],
         "classes": ["person"], "variants": [
            {"variant": "cpu", "input_size": "320x256", "min_tops": 0, "runtime": "onnx",
             "head": "yolo5", "filename": "tiny_person.onnx", "size_bytes": CPU_MODEL.len(),
             "url": format!("{base}/tiny_person.onnx")}]},
        {"id": "person_s", "task": "detection", "recommended_for": ["rknn"], "variants": [
            {"variant": "npu", "input_size": "640x512", "min_tops": 2.0, "runtime": "rknn",
             "platform": "rk3588", "head": "yolox", "classes": ["person", "rider"],
             "filename": "s_heads_rk3588.rknn", "size_bytes": NPU_MODEL.len(),
             "url": format!("{base}/s_heads_rk3588.rknn")}]},
    ]});
    let router = Router::new()
        .route(
            "/registry.json",
            get(move || async move { doc.to_string() }),
        )
        .route("/tiny_person.onnx", get(|| async { CPU_MODEL }))
        .route("/s_heads_rk3588.rknn", get(|| async { NPU_MODEL }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("{base}/registry.json")
}

/// A stock node: a config naming only where models live, and its board file.
fn node(dir: &Path, registry: &str, soc: &str, tops: f64) -> ModelEnv {
    std::fs::write(
        dir.join("config.yaml"),
        format!(
            "agent:\n  profile: drone\nvision:\n  models_dir: '{}'\n  registry_url: {registry}\n",
            dir.join("models").display()
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("board.json"),
        json!({"name": "board", "soc": soc, "npu_tops": tops}).to_string(),
    )
    .unwrap();
    ModelEnv::load(&dir.join("config.yaml"), &dir.join("board.json"), dir)
}

/// Fetch, download, select and load; the engine's view of the result.
async fn provision(dir: &Path, env: &ModelEnv, want_id: &str) -> VisionConfig {
    let models = ModelManager::new();
    models.fetch_registry(env).await;
    let id = models
        .recommended(env, "detection")
        .expect("a recommendation");
    assert_eq!(id, want_id);
    assert!(!models.installed(env, &id));
    models.start_download(env, &id).unwrap();
    let done = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let p = models.progress(&id);
            if p.state != DownloadState::Downloading {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done.state, DownloadState::Completed, "{done:?}");
    // The id the download was started with is the id that reads installed.
    assert!(models.installed(env, &id));
    let config = dir.join("config.yaml");
    let picked = select_detector(env, &models.registry(env), &config, &id, None).unwrap();
    assert!(picked.tap_enabled);
    VisionConfig::load_from(&config)
}

#[tokio::test]
async fn a_downloaded_npu_detector_reaches_the_engine_with_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let env = node(dir.path(), &registry_server().await, "RK3582", 6.0);
    let c = provision(dir.path(), &env, "person_s").await;

    assert!(c.enabled);
    assert!(
        c.tracker_enabled,
        "a configured detector turns the tracker on"
    );
    assert!(
        c.tap_sink.is_some(),
        "the engine is fed the flight camera's frames"
    );
    assert_eq!(c.backend, "auto");
    let file = dir.path().join("models").join("s_heads_rk3588.rknn");
    assert_eq!(std::fs::read(&file).unwrap(), NPU_MODEL);
    let det = c.detector.expect("a detector");
    assert_eq!(det.model_path, file.to_string_lossy());
    assert_eq!(
        ados_config::vision::auto_backend("RK3582", Some(&det.model_path), false),
        "rknn"
    );
    let meta = det.to_metadata();
    assert_eq!(meta.id, "person_s");
    assert_eq!(meta.head, DetectionHead::Yolox);
    assert_eq!((meta.input_width, meta.input_height), (640, 512));
    assert_eq!(meta.output_classes, ["person", "rider"]);
}

#[tokio::test]
async fn a_cpu_board_gets_the_cpu_detector_with_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let env = node(dir.path(), &registry_server().await, "BCM2712", 0.0);
    let c = provision(dir.path(), &env, "person_tiny").await;

    assert!(c.enabled && c.tracker_enabled && c.tap_sink.is_some());
    let det = c.detector.expect("a detector");
    assert!(det.model_path.ends_with("tiny_person.onnx"));
    let meta = det.to_metadata();
    assert_eq!(meta.id, "person_tiny");
    assert_eq!(meta.head, DetectionHead::Yolo5);
    assert_eq!((meta.input_width, meta.input_height), (320, 256));
    assert_eq!(meta.output_classes, ["person"]);
}
