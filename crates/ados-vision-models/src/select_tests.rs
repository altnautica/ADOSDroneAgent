use serde_json::json;

use super::*;
use crate::{ModelManager, CUSTOM_CATALOG};

/// A board environment: an RK3588 NPU board, or a CPU-only one.
fn env(dir: &Path, soc: &str) -> ModelEnv {
    let board = json!({"name": "board", "soc": soc, "npu_tops": 6.0});
    ModelEnv {
        models_dir: dir.to_path_buf(),
        ..ModelEnv::for_board(&dir.join("absent.yaml"), &board, dir, false)
    }
}

fn registry() -> Vec<ModelInfo> {
    [
        json!({"id": "person_big", "task": "detection", "recommended_for": ["rknn"], "variants": [
            {"runtime": "rknn", "platform": "rk3588", "head": "yolox", "input_size": "640x480",
             "classes": ["person"], "filename": "big_rk3588.rknn", "url": "http://x/a"},
            {"runtime": "onnx", "head": "yolo5", "input_size": "640x640",
             "classes": ["person"], "filename": "big.onnx", "url": "http://x/b"}]}),
        json!({"id": "person_small", "task": "detection", "classes": ["person"],
         "recommended_for": ["onnx"], "variants": [
            {"runtime": "onnx", "head": "yolo5", "input_size": "320x320",
             "filename": "small.onnx", "url": "http://x/c"}]}),
        json!({"id": "bench", "task": "detection", "benchmark_only": true, "recommended": true,
         "variants": [{"runtime": "onnx", "filename": "bench.onnx", "url": "http://x/d"}]}),
        json!({"id": "depth", "task": "depth", "recommended": true, "variants": [
            {"runtime": "onnx", "filename": "depth.onnx", "url": "http://x/e"}]}),
    ]
    .iter()
    .map(ModelInfo::from_registry)
    .collect()
}

fn touch(dir: &Path, names: &[&str]) {
    for name in names {
        std::fs::write(dir.join(name), b"m").unwrap();
    }
}

fn read(cfg: &Path) -> Yaml {
    serde_norway::from_str(&std::fs::read_to_string(cfg).unwrap()).unwrap()
}

#[test]
fn a_registry_id_means_the_installed_variant_this_board_runs() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    touch(d, &["big_rk3588.rknn", "big.onnx"]);
    let npu = resolve(&env(d, "RK3582"), &registry(), "person_big").unwrap();
    assert_eq!(
        npu,
        DetectorChoice {
            model_id: "person_big".into(),
            model_path: d.join("big_rk3588.rknn").to_string_lossy().into_owned(),
            runtime: Some("rknn".into()),
            head: Some("yolox".into()),
            input: Some((640, 480)),
            labels: vec!["person".into()],
        }
    );
    let cpu = resolve(&env(d, "BCM2712"), &registry(), "person_big").unwrap();
    assert_eq!(cpu.runtime.as_deref(), Some("onnx"));
    assert!(cpu.model_path.ends_with("big.onnx"));
    // The board's variant is not installed: nothing here runs on it.
    std::fs::remove_file(d.join("big.onnx")).unwrap();
    assert_eq!(resolve(&env(d, "BCM2712"), &registry(), "person_big"), None);
}

#[test]
fn a_board_with_a_hailo_attached_takes_the_hef_with_its_classes() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut models = registry();
    models[0]
        .variants
        .push(json!({"runtime": "hailo", "head": "yolo8",
        "input_size": "640x640", "classes": ["person", "car"], "filename": "big.hef"}));
    touch(d, &["big.onnx", "big.hef"]);
    let bare = env(d, "BCM2712");
    let hat = ModelEnv {
        has_hailo: true,
        ..bare.clone()
    };
    let choice = resolve(&hat, &models, "person_big").unwrap();
    assert_eq!(choice.runtime.as_deref(), Some("hailo"));
    assert_eq!(choice.labels, ["person", "car"]);
    let choice = resolve(&bare, &models, "person_big").unwrap();
    assert_eq!(choice.runtime.as_deref(), Some("onnx"));
}

#[test]
fn an_upload_a_file_stem_and_a_plugin_model_resolve_too() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    touch(
        d,
        &["mine.rknn", "small.onnx", "coco-cpu.onnx", "coco.onnx.tmp"],
    );
    std::fs::write(
        d.join(CUSTOM_CATALOG),
        json!([{"id": "mine", "filename": "mine.rknn", "runtime": "rknn", "head": "yolo8",
                "classes": ["cat", "dog"], "input_w": 416, "input_h": 256}])
        .to_string(),
    )
    .unwrap();
    let e = env(d, "RK3588");
    let mine = resolve(&e, &registry(), "mine").unwrap();
    assert_eq!(mine.head.as_deref(), Some("yolo8"));
    assert_eq!(mine.input, Some((416, 256)));
    assert_eq!(mine.labels, ["cat", "dog"]);
    // A variant that names no classes takes the model's.
    let stem = resolve(&e, &registry(), "small").unwrap();
    assert_eq!(
        (stem.model_id.as_str(), stem.input),
        ("small", Some((320, 320)))
    );
    assert_eq!(stem.labels, ["person"]);
    let plugin = resolve(&e, &registry(), "coco").unwrap();
    assert!(plugin.model_path.ends_with("coco-cpu.onnx"));
    assert_eq!(plugin.head, None);
    assert_eq!(resolve(&e, &registry(), "co"), None);
    assert_eq!(resolve(&e, &registry(), "missing"), None);
}

#[test]
fn a_selection_replaces_the_previous_models_description_and_keeps_the_tuning() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let cfg = d.join("config.yaml");
    touch(d, &["big_rk3588.rknn", "loose.onnx"]);
    std::fs::write(
        &cfg,
        "agent:\n  name: my-drone\nvision:\n  backend: auto\n  detector:\n    model_id: old\n    model_path: /m/old.onnx\n    crop_model_path: /m/old_320.onnx\n    crop_input_size: 320\n    rate_hz: 5.0\n    threads: 3\n",
    )
    .unwrap();
    let e = env(d, "RK3588");
    let done = select_detector(&e, &registry(), &cfg, "person_big", None).unwrap();
    assert!(done.tap_enabled);
    let y = read(&cfg);
    assert_eq!(y["agent"]["name"].as_str(), Some("my-drone"));
    assert_eq!(y["vision"]["enabled"].as_bool(), Some(true));
    assert_eq!(y["vision"]["backend"].as_str(), Some("auto"));
    assert_eq!(y["video"]["vision"]["enabled"].as_bool(), Some(true));
    let det = &y["vision"]["detector"];
    assert_eq!(det["model_id"].as_str(), Some("person_big"));
    assert_eq!(det["head"].as_str(), Some("yolox"));
    assert_eq!(det["input_width"].as_u64(), Some(640));
    assert_eq!(det["input_height"].as_u64(), Some(480));
    assert_eq!(det["class_labels"][0].as_str(), Some("person"));
    assert_eq!(det["rate_hz"].as_f64(), Some(5.0));
    assert_eq!(det["threads"].as_u64(), Some(3));
    assert!(det.get("crop_model_path").is_none());
    assert!(det.get("crop_input_size").is_none());

    // A file nothing is known about: the registry's words about the previous
    // model must not describe this one.
    let done = select_detector(&e, &registry(), &cfg, "loose", None).unwrap();
    assert!(!done.tap_enabled, "the tap is already on");
    let y = read(&cfg);
    let det = &y["vision"]["detector"];
    assert_eq!(det["model_id"].as_str(), Some("loose"));
    for key in ["head", "input_width", "input_height", "class_labels"] {
        assert!(det.get(key).is_none(), "{key}");
    }
}

#[test]
fn a_supplied_path_is_used_as_given() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    let e = env(dir.path(), "BCM2712");
    let done = select_detector(&e, &registry(), &cfg, "custom", Some("/srv/m.onnx")).unwrap();
    assert_eq!(done.choice.model_path, "/srv/m.onnx");
    assert_eq!(
        read(&cfg)["vision"]["detector"]["model_path"].as_str(),
        Some("/srv/m.onnx")
    );
}

#[test]
fn a_depth_model_or_a_missing_file_is_refused_without_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let cfg = d.join("config.yaml");
    touch(d, &["depth.onnx"]);
    let e = env(d, "BCM2712");
    let refused = |id: &str| select_detector(&e, &registry(), &cfg, id, None).unwrap_err();
    assert_eq!(refused("depth"), SelectError::NotADetector("depth".into()));
    assert_eq!(refused("person_small"), SelectError::NotInstalled);
    assert!(!cfg.exists());
}

#[test]
fn the_frame_tap_is_left_to_the_operator_and_to_captured_cameras() {
    let on = |text: &str| {
        let mut root: Mapping = serde_norway::from_str(text).unwrap();
        let turned_on = enable_vision(&mut root);
        assert_eq!(root["vision"]["enabled"].as_bool(), Some(true));
        turned_on
    };
    assert!(on("agent: {}"));
    assert!(on("cameras:\n  - id: main\n    source: /dev/video0\n"));
    assert!(!on("video:\n  vision:\n    enabled: false\n"));
    assert!(!on(
        "cameras:\n  - id: main\n    source: /dev/video0\n    capture: true\n"
    ));
}

#[test]
fn the_recommended_detector_follows_the_boards_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let m = ModelManager::new();
    m.with_registry(dir.path(), |r| r.models = registry());
    let pick = |soc: &str, task: &str| m.recommended(&env(dir.path(), soc), task);
    assert_eq!(pick("RK3588", "detection").as_deref(), Some("person_big"));
    assert_eq!(
        pick("BCM2712", "detection").as_deref(),
        Some("person_small")
    );
    // No `.rknn` file for this platform: the CPU default.
    assert_eq!(pick("RK3576", "detection").as_deref(), Some("person_small"));
    assert_eq!(pick("BCM2712", "depth").as_deref(), Some("depth"));
    assert_eq!(pick("BCM2712", "reid"), None);
}
