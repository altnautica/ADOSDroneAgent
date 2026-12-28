use super::*;

fn write_tmp(yaml: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, yaml).unwrap();
    (dir, path)
}

#[test]
fn missing_file_is_disabled_default() {
    let c = VisionConfig::load_from(std::path::Path::new("/nonexistent/config.yaml"));
    assert!(!c.enabled);
    assert!(c.profile.is_none());
    assert_eq!(c.downscale_width, 640);
    assert_eq!(c.downscale_height, 480);
    assert_eq!(c.slot_count, 4);
    assert_eq!(c.backend, "auto");
    assert_eq!(
        c.vision_socket_path(),
        format!("{}/vision.sock", default_socket_dir())
    );
}

#[test]
fn no_vision_block_keeps_profile_but_disabled() {
    let yaml = "agent:\n  profile: drone\n";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    assert!(!c.enabled);
    assert_eq!(c.profile.as_deref(), Some("drone"));
    assert!(!c.is_ground_station());
}

#[cfg(unix)]
#[test]
fn full_vision_block_loads() {
    let yaml = "\
agent:
  profile: drone
vision:
  enabled: true
  socket_dir: /tmp/run
  downscale_width: 1280
  downscale_height: 720
  slot_count: 6
  backend: rknn
simulation:
  enabled: true
video:
  vision:
    enabled: true
cameras:
  - id: main
    source: /dev/video0
  - id: cam_fl
    source: rtsp://192.168.1.50:8554/we_v0_cam_fl
    format: gray8
    capture: true
    trigger: hub
";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    assert!(c.enabled);
    assert_eq!(c.profile.as_deref(), Some("drone"));
    assert_eq!(c.socket_dir, "/tmp/run");
    assert_eq!(c.downscale_width, 1280);
    assert_eq!(c.slot_count, 6);
    assert_eq!(c.backend, "rknn");
    // Only the captured entry is the engine's; its trigger channel is its
    // list index.
    assert_eq!(c.cameras.len(), 1);
    assert_eq!(c.cameras[0].id, "cam_fl");
    assert_eq!(c.cameras[0].trigger_channel, Some(1));
    // The config names no sink: the tap socket in this host's run dir.
    let sink = ados_protocol::paths::run_path("vision-tap-main.sock");
    assert_eq!(c.tap_sink.as_deref(), sink.to_str());
    assert!(c.sim.enabled());
    // No modelled latency written: the measured one stands in.
    assert_eq!(c.sim.latency_ms, None);
    assert_eq!(c.vision_socket_path(), "/tmp/run/vision.sock");
    assert_eq!(c.rknn_socket_path(), "/tmp/run/vision-rknn.sock");
    assert_eq!(
        c.detections_socket_path(),
        "/tmp/run/vision-detections.sock"
    );
    assert_eq!(c.frames_socket_path(), "/tmp/run/vision-frames.sock");
    assert_eq!(c.subject_socket_path(), "/tmp/run/vision-subject.sock");
}

#[test]
fn the_tracker_follows_the_detector_unless_set() {
    let load = |yaml: &str| {
        let (_d, p) = write_tmp(yaml);
        VisionConfig::load_from(&p).tracker_enabled
    };
    let det = "  detector:\n    model_id: p\n    model_path: /m/p.onnx\n";
    assert!(load(&format!("vision:\n  enabled: true\n{det}")));
    assert!(!load("vision:\n  enabled: true\n"));
    assert!(!load(&format!("vision:\n  tracker_enabled: false\n{det}")));
    assert!(load("vision:\n  tracker_enabled: true\n"));
}

#[test]
fn auto_resolves_by_the_board_and_the_detector_file() {
    let resolved = |yaml: &str, soc: &str, has_hailo: bool| {
        let (_d, p) = write_tmp(yaml);
        VisionConfig::load_from(&p)
            .backend_for(soc, has_hailo)
            .to_string()
    };
    let named = |yaml: &str, soc: &str| resolved(yaml, soc, false);
    let onnx = "vision:\n  detector:\n    model_id: p\n    model_path: /m/p.onnx\n";
    assert_eq!(named("vision: {}\n", "RK3588"), "rknn");
    assert_eq!(named(onnx, "RK3588"), "onnx");
    assert_eq!(named("vision:\n  backend: mock\n", "RK3588"), "mock");
    let hef = "vision:\n  detector:\n    model_id: p\n    model_path: /m/p.hef\n";
    assert_eq!(resolved(hef, "BCM2712", true), "hailo");
    assert_eq!(resolved(onnx, "BCM2712", true), "onnx");
}

#[test]
fn tracker_and_reid_default_off_and_parse() {
    // A config with no tracker/reid keys leaves both off and the model ids
    // unset.
    let c = VisionConfig::default();
    assert!(!c.tracker_enabled);
    assert!(!c.reid_enabled);
    assert!(c.reid_model_id.is_none());
    assert!(c.designate_camera.is_none());

    let yaml = "\
vision:
  enabled: true
  tracker_enabled: true
  reid_enabled: true
  reid_model_id: com.example.reid-osnet
  designate_camera: uvc-0
";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    assert!(c.tracker_enabled);
    assert!(c.reid_enabled);
    assert_eq!(c.reid_model_id.as_deref(), Some("com.example.reid-osnet"));
    assert_eq!(c.designate_camera.as_deref(), Some("uvc-0"));

    // A vision block that omits the new keys keeps them at the safe default.
    let yaml2 = "vision:\n  enabled: true\n";
    let (_d2, p2) = write_tmp(yaml2);
    let c2 = VisionConfig::load_from(&p2);
    assert!(c2.enabled);
    assert!(!c2.tracker_enabled);
    assert!(!c2.reid_enabled);
}

#[test]
fn detector_absent_by_default_and_parses_to_metadata() {
    use ados_protocol::framebus::{DetectionHead, FrameFormat, ModelExecution, ModelKind};

    // No detector key ⇒ the engine drives no inference of its own.
    assert!(VisionConfig::default().detector.is_none());

    let yaml = "\
vision:
  enabled: true
  detector:
    model_id: com.example.coco-yolov8n
    model_path: /var/ados/models/coco_yolov8n_640_int8.rknn
    class_labels: [person, bicycle, car]
";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    let det = c.detector.expect("detector parsed");
    assert_eq!(det.model_id, "com.example.coco-yolov8n");
    // input dims default to 640 when the YAML omits them.
    assert_eq!(det.input_width, 640);
    assert_eq!(det.input_height, 640);

    let meta = det.to_metadata();
    assert_eq!(meta.id, "com.example.coco-yolov8n");
    assert!(matches!(meta.kind, ModelKind::Detection));
    assert!(matches!(meta.execution, ModelExecution::EngineRun));
    assert!(matches!(meta.input_format, FrameFormat::Rgb24));
    assert!(matches!(meta.head, DetectionHead::Yolo8));
    assert_eq!(meta.input_width, 640);
    assert_eq!(
        meta.model_path.as_deref(),
        Some("/var/ados/models/coco_yolov8n_640_int8.rknn")
    );
    assert_eq!(meta.output_classes, vec!["person", "bicycle", "car"]);

    // A vision block without a detector keeps it absent.
    let (_d2, p2) = write_tmp("vision:\n  enabled: true\n");
    assert!(VisionConfig::load_from(&p2).detector.is_none());
}

#[test]
fn demand_keys_ship_their_defaults_and_parse() {
    // Shipped defaults, with and without a vision block.
    let (_d0, p0) = write_tmp("vision:\n  enabled: true\n");
    for c in [VisionConfig::default(), VisionConfig::load_from(&p0)] {
        assert_eq!(c.detection_demand, DetectionDemandMode::OnDemand);
        assert_eq!(c.designate_hold_s, 30.0);
        assert_eq!(c.decode_threads, 1);
        assert_eq!(c.max_box_area_frac, 0.5);
        assert_eq!(c.detector_threads(), 1);
        assert_eq!(c.detection_policy(), DetectionPolicy::default());
    }

    let yaml = "\
vision:
  enabled: true
  detection_demand: always
  designate_hold_s: 12.5
  decode_threads: 2
  max_box_area_frac: 0.8
  detector:
    model_id: det
    model_path: /m.onnx
    threads: 2
";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    assert_eq!(c.detection_demand, DetectionDemandMode::Always);
    assert_eq!(c.decode_threads, 2);
    assert_eq!(c.detector_threads(), 2);
    let policy = c.detection_policy();
    assert_eq!(policy.mode, DetectionDemandMode::Always);
    assert_eq!(policy.designate_hold_ms, 12_500);
    assert_eq!(policy.max_box_area_frac, 0.8);
}

#[test]
fn confidence_thresholds_ship_their_defaults_parse_and_clamp() {
    let (_d0, p0) = write_tmp("vision:\n  enabled: true\n");
    let policy = VisionConfig::load_from(&p0).detection_policy();
    assert_eq!(
        (policy.confidence_threshold, policy.whole_frame_conf),
        (0.25, 0.45)
    );
    let (_d, p) = write_tmp(
        "vision:\n  enabled: true\n  confidence_threshold: 0.3\n  whole_frame_conf: 0.6\n",
    );
    let policy = VisionConfig::load_from(&p).detection_policy();
    assert_eq!(
        (policy.confidence_threshold, policy.whole_frame_conf),
        (0.3, 0.6)
    );
    // Below the detector's decode floor reads as the floor; above 1 as 1.
    let (_d2, p2) = write_tmp(
        "vision:\n  enabled: true\n  confidence_threshold: 0.0\n  whole_frame_conf: 1.5\n",
    );
    let policy = VisionConfig::load_from(&p2).detection_policy();
    assert_eq!(
        policy.confidence_threshold,
        crate::backend::DETECTION_DECODE_FLOOR
    );
    assert_eq!(policy.whole_frame_conf, 1.0);
}

#[test]
fn a_detector_model_id_never_reads_as_a_plugins() {
    let (_d, p) =
        write_tmp("vision:\n  detector:\n    model_id: coco/yolov8n\n    model_path: /m.onnx\n");
    let c = VisionConfig::load_from(&p);
    let det = c.detector.as_ref().unwrap();
    assert_eq!(det.model_id, "coco_yolov8n");
    assert!(!ados_protocol::vision_rpc::is_owned_model_id(&det.model_id));
}

#[test]
fn an_absent_detector_rate_is_ten_hz_and_an_explicit_zero_is_unpaced() {
    let (_d, p) = write_tmp("vision:\n  detector:\n    model_id: det\n    model_path: /m.onnx\n");
    let c = VisionConfig::load_from(&p);
    let det = c.detector.as_ref().unwrap();
    assert_eq!(det.rate_hz, 10.0);
    assert_eq!(c.detector_threads(), 2);
    // No crop model: the crop pass runs the detector. The whole frame runs
    // twice a second while a designated subject is tracked on its crop.
    assert!(det.crop_metadata().is_none());
    assert_eq!(det.full_frame_interval_ns(), 500_000_000);
    let (_d0, p0) = write_tmp(
        "vision:\n  detector:\n    model_id: det\n    model_path: /m.onnx\n    rate_hz: 0\n",
    );
    assert_eq!(VisionConfig::load_from(&p0).detector.unwrap().rate_hz, 0.0);
    // A zero thread count still runs on one.
    let (_dt, pt) = write_tmp(
        "vision:\n  detector:\n    model_id: det\n    model_path: /m.onnx\n    threads: 0\n",
    );
    assert_eq!(VisionConfig::load_from(&pt).detector_threads(), 1);
}

#[test]
fn a_crop_model_registers_beside_the_detector_and_the_whole_frame_rate_is_capped() {
    let (_d, p) = write_tmp(
        "vision:\n  detector:\n    model_id: det\n    model_path: /m640.onnx\n    head: yolo5\n    class_labels: [person]\n    crop_model_path: /m320.onnx\n    crop_input_size: 320\n    full_frame_hz: 1\n",
    );
    let det = VisionConfig::load_from(&p).detector.unwrap();
    let crop = det.crop_metadata().unwrap();
    assert_eq!(crop.id, "det.crop");
    assert_eq!(crop.model_path.as_deref(), Some("/m320.onnx"));
    assert_eq!(crop.output_classes, vec!["person".to_string()]);
    assert_eq!((crop.input_width, crop.input_height), (320, 320));
    assert_eq!(crop.head, ados_protocol::framebus::DetectionHead::Yolo5);
    assert_eq!(det.full_frame_interval_ns(), 1_000_000_000);
    // A whole-frame rate at the detector's rate (or off) runs it every batch.
    for yaml in ["full_frame_hz: 10", "full_frame_hz: 0"] {
        let (_d, p) = write_tmp(&format!(
            "vision:\n  detector:\n    model_id: det\n    model_path: /m.onnx\n    {yaml}\n"
        ));
        let det = VisionConfig::load_from(&p).detector.unwrap();
        assert_eq!(det.full_frame_interval_ns(), 0, "{yaml}");
    }
}

#[test]
fn the_detector_head_names_map_to_their_layouts() {
    use ados_protocol::framebus::DetectionHead;
    for (name, head) in [
        ("yolox", DetectionHead::Yolox),
        ("YOLOX", DetectionHead::Yolox),
        ("yolov5", DetectionHead::Yolo5),
        ("yolo8", DetectionHead::Yolo8),
        ("", DetectionHead::Yolo8),
    ] {
        let (_d, p) = write_tmp(&format!(
            "vision:\n  detector:\n    model_id: det\n    model_path: /m.rknn\n    head: \"{name}\"\n"
        ));
        let det = VisionConfig::load_from(&p).detector.unwrap();
        assert_eq!(det.to_metadata().head, head, "{name}");
    }
}

#[test]
fn reid_absent_by_default_and_parses_to_portrait_metadata() {
    use ados_protocol::framebus::{FrameFormat, ModelExecution, ModelKind};

    // No reid key ⇒ the tracker stays motion-only.
    assert!(VisionConfig::default().reid.is_none());

    let yaml = "\
vision:
  enabled: true
  tracker_enabled: true
  reid_enabled: true
  reid_model_id: com.example.reid-osnet
  reid:
    model_id: com.example.reid-osnet
    model_path: /var/ados/models/osnet_x0_5_reid.rknn
";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    assert!(c.reid_enabled);
    let reid = c.reid.expect("reid parsed");
    assert_eq!(reid.model_id, "com.example.reid-osnet");
    // OSNet input defaults: 128 wide x 256 tall (portrait, person-shaped).
    assert_eq!(reid.input_width, 128);
    assert_eq!(reid.input_height, 256);

    let meta = reid.to_metadata();
    assert_eq!(meta.id, "com.example.reid-osnet");
    assert!(matches!(meta.kind, ModelKind::Tracking));
    assert!(matches!(meta.execution, ModelExecution::EngineRun));
    assert!(matches!(meta.input_format, FrameFormat::Rgb24));
    assert_eq!(meta.input_width, 128);
    assert_eq!(meta.input_height, 256);
    assert!(meta.output_classes.is_empty(), "an embedder has no classes");
    assert_eq!(
        meta.model_path.as_deref(),
        Some("/var/ados/models/osnet_x0_5_reid.rknn")
    );
}

#[test]
fn ground_station_gate() {
    let yaml = "agent:\n  profile: ground_station\nvision:\n  enabled: true\n";
    let (_d, p) = write_tmp(yaml);
    assert!(VisionConfig::load_from(&p).is_ground_station());
    let yaml2 = "agent:\n  profile: ground-station\nvision:\n  enabled: true\n";
    let (_d2, p2) = write_tmp(yaml2);
    assert!(VisionConfig::load_from(&p2).is_ground_station());
}

#[test]
fn vision_profile_overrides_agent_profile() {
    let yaml = "\
agent:
  profile: drone
vision:
  enabled: true
  profile: ground_station
";
    let (_d, p) = write_tmp(yaml);
    assert!(VisionConfig::load_from(&p).is_ground_station());
}

#[test]
fn malformed_yaml_falls_back_to_default() {
    let yaml = "this: : not [valid yaml }}}";
    let (_d, p) = write_tmp(yaml);
    let c = VisionConfig::load_from(&p);
    assert!(!c.enabled);
}

#[test]
fn effective_slot_count_clamps_to_the_header_range() {
    // The default is in range and unchanged.
    let c = VisionConfig::default();
    assert_eq!(c.effective_slot_count(), default_slot_count());

    // A misconfigured huge depth clamps to the header maximum instead of
    // silently truncating the writer/reader slot math.
    let huge = VisionConfig {
        slot_count: 100_000,
        ..VisionConfig::default()
    };
    assert_eq!(
        huge.effective_slot_count(),
        ados_protocol::framebus::MAX_SLOT_COUNT
    );

    // A too-small depth is raised to the two-slot floor.
    let tiny = VisionConfig {
        slot_count: 0,
        ..VisionConfig::default()
    };
    assert_eq!(tiny.effective_slot_count(), 2);
}

/// The simulated capture rig's config has no `vision:` block: the engine
/// still runs, because it owns the captured cameras.
#[test]
fn captured_cameras_run_the_engine_without_a_vision_block() {
    let (_d, p) = write_tmp(include_str!(
        "../../ados-config/tests/fixtures/sim-capture-config.yaml"
    ));
    let c = VisionConfig::load_from(&p);
    assert!(!c.enabled);
    assert!(c.should_run());
    assert!(c.sim.enabled());
    let ids: Vec<&str> = c.cameras.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["cam_fl", "cam_fr"]);
    assert!(c.tap_sink.is_none());
    // Nothing captured and vision off: idle.
    let (_d2, p2) = write_tmp("agent:\n  profile: drone\n");
    assert!(!VisionConfig::load_from(&p2).should_run());
}

/// One invalid captured entry does not take the other cameras down; it is
/// kept aside for the status sidecar.
#[test]
fn an_invalid_entry_is_reported_and_the_rest_run() {
    let (_d, p) = write_tmp(
        "cameras:\n  - { id: cam_fl, source: /dev/video0, capture: true }\n  - { id: cam_fr, source: /dev/video2, capture: true, trigger: sometimes }\n",
    );
    let c = VisionConfig::load_from(&p);
    let ids: Vec<&str> = c.cameras.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["cam_fl"]);
    assert_eq!(c.invalid_cameras.len(), 1);
    assert_eq!(c.invalid_cameras[0].id, "cam_fr");
    assert_eq!(c.invalid_cameras[0].index, 1);
}
