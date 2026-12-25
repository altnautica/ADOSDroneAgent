use super::detector::enable_vision_config;
use super::rknn::board_identity;
use super::*;

#[test]
fn rockchip_carriers_count_as_npu_boards_by_their_compatible_soc() {
    // Device-tree model + compatible as the kernel reports them; the model
    // alone names no SoC on these carriers.
    for (model, compatible) in [
        ("Radxa ROCK 5B+", "radxa,rock-5b-plus\0rockchip,rk3588\0"),
        (
            "Radxa CM4 IO Board",
            "radxa,cm4-io\0radxa,cm4\0rockchip,rk3588s\0",
        ),
        (
            "Orange Pi 5",
            "rockchip,rk3588s-orangepi-5\0rockchip,rk3588\0",
        ),
        ("Radxa ROCK 5C", "radxa,rock-5c\0rockchip,rk3588s\0"),
        (
            "Rockchip RK3576 EVB1 V10 Board",
            "rockchip,rk3576-evb1-v10\0rockchip,rk3576\0",
        ),
    ] {
        let id = board_identity(model, compatible);
        assert!(id.starts_with(model), "{id}");
        assert!(!id.contains('\0'), "{id:?}");
        assert!(is_npu_board(&id), "{id}");
        // The onnx vision build stays an ONNX-fallback choice on these boards.
        assert!(!crate::binaries::board_prefers_onnx_vision(&id), "{id}");
    }
    for (model, compatible) in [
        ("Radxa CM3 IO", "radxa,cm3-io\0radxa,cm3\0rockchip,rk3566\0"),
        (
            "Raspberry Pi 5 Model B Rev 1.0",
            "raspberrypi,5-model-b\0brcm,bcm2712\0",
        ),
        ("", ""),
    ] {
        assert!(!is_npu_board(&board_identity(model, compatible)), "{model}");
    }
    // A Pi 5 still gets the onnx build through its model string.
    let pi = board_identity(
        "Raspberry Pi 5 Model B Rev 1.0",
        "raspberrypi,5-model-b\0brcm,bcm2712\0",
    );
    assert!(crate::binaries::board_prefers_onnx_vision(&pi));
    assert_eq!(board_identity("rock-5c-lite\0", ""), "rock-5c-lite");
}

#[test]
fn npu_boards_match_across_soc_slug_and_display_name() {
    // A SoC string, a board slug, and a full display name all resolve.
    assert!(is_npu_board("rk3588"));
    assert!(is_npu_board("Radxa ROCK 5C Lite (RK3582)"));
    assert!(is_npu_board("rock-5c-lite"));
    assert!(is_npu_board("Orange Pi 5 Plus"));
    assert!(is_npu_board("rk3576"));
    // The ROCK 5C device tree reports "Radxa ROCK 5C" with no SoC in it.
    assert!(is_npu_board("Radxa ROCK 5C"));
}

/// The `model_patterns` of a board profile in the HAL probe crate.
fn hal_model_patterns(stem: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ados-hal-probe/boards")
        .join(format!("{stem}.yaml"));
    let doc: serde_norway::Value =
        serde_norway::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc["model_patterns"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn every_rock_5c_lite_hal_pattern_is_an_npu_board() {
    // Whatever string the board reports, the NPU step provisions it.
    let patterns = hal_model_patterns("rock-5c-lite");
    assert!(!patterns.is_empty());
    for p in patterns {
        assert!(is_npu_board(&p), "{p}");
    }
}

#[test]
fn non_npu_boards_do_not_match() {
    // The small-NPU / no-NPU boards the sidecar does not target.
    assert!(!is_npu_board("Raspberry Pi 4 Model B"));
    assert!(!is_npu_board("Raspberry Pi Compute Module 4"));
    assert!(!is_npu_board("rk3566"));
    // A Jetson has no RKNN NPU: the RKNN runtime and sidecar cannot run there.
    assert!(!is_npu_board("NVIDIA Jetson Orin Nano"));
    assert!(!is_npu_board("tegra234"));
    assert!(!is_npu_board(""));
    assert!(!is_npu_board("unknown"));
    assert_eq!(board_accelerator("Raspberry Pi 4 Model B", "none"), None);
    assert_eq!(board_accelerator("rk3566", "none"), None);
    assert_eq!(board_accelerator("", "none"), None);
}

#[test]
fn every_orange_pi_5_hal_pattern_resolves_the_npu_detector_with_an_onnx_fallback() {
    let patterns = hal_model_patterns("orange-pi-5");
    assert!(!patterns.is_empty());
    let onnx_build = "ados-vision-onnx-aarch64";
    for p in patterns.iter().map(String::as_str).chain([
        "orange-pi-5",
        "Orange Pi 5 rockchip,rk3588s-orangepi-5 rockchip,rk3588",
    ]) {
        let accel = board_accelerator(p, "none");
        assert_eq!(accel, Some(Accelerator::Rknn), "{p}");
        let accel = accel.unwrap();
        // A platform `.rknn` detector runs on the NPU sidecar with the default
        // (no-ONNX) vision build.
        assert_eq!(accel.detector_backend("rknn"), "rknn");
        assert_ne!(
            crate::binaries::vision_binary(p, Some("rknn")).asset_name("aarch64"),
            onnx_build,
            "{p}"
        );
        // No platform file: the ONNX detector on the CPU, with the onnx build.
        let fallback = accel.detector_backend("onnx");
        assert_eq!(fallback, "onnx");
        assert_eq!(
            crate::binaries::vision_binary(p, Some(fallback)).asset_name("aarch64"),
            onnx_build,
            "{p}"
        );
        assert_eq!(accel.default_backend(), "rknn");
    }
}

#[test]
fn every_jetson_orin_nano_hal_pattern_resolves_the_onnx_cuda_detector() {
    let patterns = hal_model_patterns("jetson-orin-nano");
    assert!(!patterns.is_empty());
    for p in patterns.iter().map(String::as_str).chain([
        "NVIDIA Jetson Orin Nano Developer Kit nvidia,p3768-0000+p3767-0005 nvidia,tegra234",
    ]) {
        assert!(!is_npu_board(p), "{p}");
        let accel = board_accelerator(p, "onnx");
        assert_eq!(accel, Some(Accelerator::Cuda), "{p}");
        let accel = accel.unwrap();
        // Every detector file a Jetson fetches is an ONNX one, run on the CUDA
        // execution provider (the engine falls back to the CPU without it).
        assert_eq!(accel.detector_backend("onnx"), "onnx-cuda");
        assert_eq!(accel.default_backend(), "onnx-cuda");
        // The onnx-enabled vision build carries the onnx-cuda backend.
        assert_eq!(
            crate::binaries::vision_binary(p, None).asset_name("aarch64"),
            "ados-vision-onnx-aarch64",
            "{p}"
        );
    }
    // The Maxwell-era Jetson Nano is not the Orin: no CUDA provisioning for it.
    for p in hal_model_patterns("jetson-nano") {
        assert_eq!(board_accelerator(&p, "none"), None, "{p}");
    }
}

#[test]
fn wheel_cp_tag_maps_supported_pythons_and_rejects_others() {
    // The 2.3.2 toolkit ships cp37–cp312 aarch64 wheels.
    assert_eq!(wheel_cp_tag(3, 11).as_deref(), Some("cp311"));
    assert_eq!(wheel_cp_tag(3, 12).as_deref(), Some("cp312"));
    assert_eq!(wheel_cp_tag(3, 10).as_deref(), Some("cp310"));
    assert_eq!(wheel_cp_tag(3, 7).as_deref(), Some("cp37"));
    // 3.13+ has no published wheel at this toolkit version → None (the
    // caller fails loudly with an actionable reason, never a silent skip).
    assert_eq!(wheel_cp_tag(3, 13), None);
    // A non-3 major never matches.
    assert_eq!(wheel_cp_tag(2, 7), None);
}

#[test]
fn wheel_filename_uses_the_abi_tag() {
    // Every cp tag >= 3.8 repeats the cp tag as the ABI tag.
    assert_eq!(
        wheel_filename("cp311"),
        "rknn_toolkit_lite2-2.3.2-cp311-cp311-manylinux_2_17_aarch64.manylinux2014_aarch64.whl"
    );
    // cp37 uses the cp37m ABI tag.
    assert_eq!(
        wheel_filename("cp37"),
        "rknn_toolkit_lite2-2.3.2-cp37-cp37m-manylinux_2_17_aarch64.manylinux2014_aarch64.whl"
    );
}

fn read_yaml(path: &Path) -> serde_norway::Value {
    serde_norway::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A Rockchip board whose platform the registry has no `.rknn` file for runs
/// the ONNX detector on the CPU, and the fetch step then installs the
/// onnx-enabled vision build instead of the default (no-ONNX) one.
#[test]
fn an_onnx_fallback_on_a_rockchip_board_picks_the_onnx_vision_build() {
    for board in hal_model_patterns("rock-5c-lite") {
        assert!(
            crate::binaries::wants_onnx_vision(&board, Some("onnx")),
            "{board}"
        );
        assert!(
            !crate::binaries::wants_onnx_vision(&board, Some("rknn")),
            "{board}"
        );
    }
}

/// Every board whose profile runs its detector on the CPU or a GPU through
/// ONNX is provisioned a detector, and fetches the vision build that runs it.
#[test]
fn every_onnx_inference_board_is_provisioned() {
    let onnx: Vec<_> = ados_hal_probe::board_sidecar::load_profiles()
        .into_iter()
        .filter(|p| p.compute.local_inference.as_deref() == Some("onnx"))
        .collect();
    assert!(onnx.iter().any(|p| p.stem == "rpi5"));
    for p in &onnx {
        assert!(board_accelerator(&p.stem, "onnx").is_some(), "{}", p.stem);
        assert!(
            crate::binaries::board_prefers_onnx_vision(&p.stem),
            "{}",
            p.stem
        );
    }
    assert_eq!(board_accelerator("rpi5", "onnx"), Some(Accelerator::Cpu));
    assert_eq!(Accelerator::Cpu.detector_backend("onnx"), "onnx");
}

/// The board fingerprint of a profile, as the HAL resolves it.
fn fingerprint(stem: &str) -> BoardFingerprint {
    let facts = ados_hal_probe::board_sidecar::HostFacts {
        board_override: stem.to_string(),
        ..Default::default()
    };
    resolve(&load_profiles(), &facts)
}

/// Serve `routes` (path, body) over HTTP on loopback for the test's lifetime.
fn serve(listener: std::net::TcpListener, routes: Vec<(&'static str, Vec<u8>)>) {
    use std::io::{BufRead, BufReader, Write};
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            let mut lines = BufReader::new(conn.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            let path = request.split(' ').nth(1).unwrap();
            let (status, body) = match routes.iter().find(|(p, _)| *p == path) {
                Some((_, body)) => ("200 OK", body.as_slice()),
                None => ("404 Not Found", &b""[..]),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            conn.write_all(head.as_bytes()).unwrap();
            conn.write_all(body).unwrap();
        }
    });
}

/// A config whose registry and models are served on loopback, with `served`
/// saying whether the model file itself is there.
fn config_with_registry(dir: &Path, served: bool) -> std::path::PathBuf {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let registry = serde_json::json!({"models": [
        {"id": "person_big", "task": "detection", "classes": ["person"],
         "recommended_for": ["rknn"], "variants": [
            {"runtime": "rknn", "platform": "rk3588", "head": "yolox",
             "input_size": "640x640", "min_tops": 2.0,
             "filename": "big_rk3588.rknn", "url": format!("{base}/big_rk3588.rknn")}]},
        {"id": "person_small", "task": "detection", "classes": ["person"],
         "recommended_for": ["onnx"], "variants": [
            {"runtime": "onnx", "head": "yolo5", "input_size": "320x320", "min_tops": 0,
             "filename": "small.onnx", "url": format!("{base}/small.onnx")}]},
    ]});
    let mut routes = vec![("/registry.json", registry.to_string().into_bytes())];
    if served {
        routes.push(("/big_rk3588.rknn", b"npu".to_vec()));
        routes.push(("/small.onnx", b"cpu".to_vec()));
    }
    serve(listener, routes);
    let cfg = dir.join("config.yaml");
    std::fs::write(
        &cfg,
        format!(
            "agent:\n  name: my-drone\nvision:\n  models_dir: '{}'\n  registry_url: {base}/registry.json\n",
            dir.join("models").display()
        ),
    )
    .unwrap();
    cfg
}

#[test]
fn a_fresh_board_gets_its_recommended_detector_and_vision_turned_on() {
    for (stem, accel, backend, id, file, head, size) in [
        (
            "rock-5c-lite",
            Accelerator::Rknn,
            "rknn",
            "person_big",
            "big_rk3588.rknn",
            "yolox",
            640,
        ),
        (
            "rpi5",
            Accelerator::Cpu,
            "onnx",
            "person_small",
            "small.onnx",
            "yolo5",
            320,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config_with_registry(dir.path(), true);
        let named = provision_vision(&cfg, &fingerprint(stem), stem, accel).unwrap();
        assert_eq!(named, backend, "{stem}");
        let y = read_yaml(&cfg);
        assert_eq!(y["agent"]["name"].as_str(), Some("my-drone"));
        assert_eq!(y["vision"]["enabled"].as_bool(), Some(true));
        assert_eq!(y["vision"]["backend"].as_str(), Some(backend));
        assert_eq!(y["video"]["vision"]["enabled"].as_bool(), Some(true));
        let det = &y["vision"]["detector"];
        assert_eq!(det["model_id"].as_str(), Some(id));
        let path = dir.path().join("models").join(file);
        assert_eq!(det["model_path"].as_str(), path.to_str());
        assert!(path.is_file());
        assert_eq!(det["head"].as_str(), Some(head));
        assert_eq!(det["input_width"].as_u64(), Some(size));
        assert_eq!(det["input_height"].as_u64(), Some(size));
        assert_eq!(det["class_labels"][0].as_str(), Some("person"));
    }
}

#[test]
fn a_failed_model_fetch_still_turns_vision_on() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_with_registry(dir.path(), false);
    let board = fingerprint("rock-5c-lite");
    let err = provision_vision(&cfg, &board, "rock-5c-lite", Accelerator::Rknn).unwrap_err();
    assert!(err.contains("person_big"), "{err}");
    let y = read_yaml(&cfg);
    assert_eq!(y["vision"]["enabled"].as_bool(), Some(true));
    assert_eq!(y["vision"]["backend"].as_str(), Some("rknn"));
    assert!(y["vision"].get("detector").is_none());
}

#[test]
fn a_configured_detector_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(
        &cfg,
        "vision:\n  backend: onnx\n  detector:\n    model_id: operator-choice\n    model_path: /custom.onnx\n",
    )
    .unwrap();
    let board = fingerprint("rock-5c-lite");
    let named = provision_vision(&cfg, &board, "rock-5c-lite", Accelerator::Rknn).unwrap();
    assert_eq!(named, "onnx", "the operator's backend stays");
    let y = read_yaml(&cfg);
    let det = &y["vision"]["detector"];
    assert_eq!(det["model_id"].as_str(), Some("operator-choice"));
    assert_eq!(det["model_path"].as_str(), Some("/custom.onnx"));
}

#[test]
fn an_unparseable_config_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    let corrupt = "agent:\n  name: n\nvision: [unclosed\n";
    std::fs::write(&cfg, corrupt).unwrap();
    assert!(enable_vision_config(&cfg, Some("rknn"), "rknn").is_err());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), corrupt);
}

#[test]
fn urls_pin_the_toolkit_version_and_arch() {
    let w = wheel_url("cp311");
    assert!(w.contains("/v2.3.2/rknn-toolkit-lite2/packages/"));
    assert!(w.contains("cp311"));
    assert!(w.ends_with(".whl"));

    let lib = librknnrt_url();
    assert!(lib.contains("/v2.3.2/rknpu2/runtime/Linux/librknn_api/aarch64/librknnrt.so"));
    assert!(lib.starts_with("https://"));
}

#[test]
fn enabling_vision_picks_the_backend_and_keeps_other_keys() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "agent:\n  name: n\n").unwrap();
    // No detector written and none named: the board's default.
    assert_eq!(
        enable_vision_config(&cfg, None, "onnx-cuda").unwrap(),
        "onnx-cuda"
    );
    // A named backend is kept unless a detector was just written for another.
    assert_eq!(
        enable_vision_config(&cfg, None, "rknn").unwrap(),
        "onnx-cuda"
    );
    assert_eq!(
        enable_vision_config(&cfg, Some("onnx"), "rknn").unwrap(),
        "onnx"
    );
    let y = read_yaml(&cfg);
    assert_eq!(y["agent"]["name"].as_str(), Some("n"));
    assert_eq!(y["vision"]["enabled"].as_bool(), Some(true));
    assert_eq!(y["vision"]["backend"].as_str(), Some("onnx"));
}
