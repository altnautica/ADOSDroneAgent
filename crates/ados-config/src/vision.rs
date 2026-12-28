//! Whether the vision engine runs on this node, and which inference backend
//! `vision.backend: auto` means on its board.
//!
//! The backend: the one resolver the vision engine, the model cache and the installer
//! share. It reads the SoC the board probe published (`board.json`) and whether
//! a Hailo accelerator is attached, so every process picks the same backend for
//! the same board.

use std::path::Path;

use serde::Deserialize;

/// Whether the supervisor lets the vision engine run on the node `config_yaml`
/// describes, `profile_conf` being its profile sentinel: the engine's row in
/// the unit table is on the node's profile, and the node is not a lean headless
/// one that drops it. A camera marked `capture: true` has no owner where this
/// is false.
pub fn engine_runs(config_yaml: &Path, profile_conf: &Path) -> bool {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Raw {
        agent: Agent,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Agent {
        profile: Option<String>,
        headless: bool,
    }
    let Agent { profile, headless } =
        crate::load_yaml_or_default::<Raw>(config_yaml, "agent").agent;
    let profile = crate::resolve_profile(profile.as_deref(), profile_conf).replace('-', "_");
    ados_protocol::units::find("ados-vision")
        .is_some_and(|u| u.on_profile(&profile) && (u.headless_keep || !headless))
}

/// The SoC of the board fingerprint at `board_json`; `None` when the file is
/// absent or unreadable, or the board probe did not recognise the SoC.
pub fn board_soc(board_json: &Path) -> Option<String> {
    let doc: serde_json::Value =
        ados_protocol::sidecar::read_fresh_from(board_json, "board", std::time::SystemTime::now())
            .fresh()?;
    let soc = doc.get("soc")?.as_str()?.trim();
    (!soc.is_empty() && soc != "unknown").then(|| soc.to_string())
}

/// The RKNN target platform (`rk3588` or `rk3576`) a board's NPU runs, from a
/// platform token, SoC string, board slug or display name; `None` without an
/// NPU the agent has models for. The RK3582 is a binned RK3588S and runs
/// RK3588 files.
pub fn rknn_platform(board: &str) -> Option<&'static str> {
    const RK3588: [&str; 10] = [
        "rk3588",
        "rk3582",
        "orange-pi-5",
        "orange pi 5",
        "orangepi5",
        "orangepi-5",
        "orangepi 5",
        "rock-5c",
        "rock5c",
        "rock 5c",
    ];
    let b = board.to_lowercase();
    if b.contains("rk3576") {
        Some("rk3576")
    } else if RK3588.iter().any(|k| b.contains(k)) {
        Some("rk3588")
    } else {
        None
    }
}

/// The device node the Hailo PCIe driver creates for its first accelerator (a
/// Raspberry Pi AI HAT). The HAT is an add-on, so no SoC or board name says it
/// is there.
pub const HAILO_DEVICE: &str = "/dev/hailo0";

/// Whether a Hailo accelerator is attached and its driver is loaded.
pub fn hailo_present() -> bool {
    Path::new(HAILO_DEVICE).exists()
}

/// The backend `auto` resolves to for a board's `soc`, the configured detector
/// file and whether a Hailo accelerator is attached ([`hailo_present`]).
///
/// An attached Hailo runs its sidecar (`hailo`), and a board with an RKNN NPU
/// runs that one's (`rknn`); neither loads an `.onnx` detector. A `.hef`
/// detector is for the Hailo whether or not it is attached yet: nothing else
/// loads it, and the driver may come up after the engine. On a board with
/// both, an `.rknn` detector goes to the NPU it is built for. Every other board
/// runs ONNX: on the CUDA GPU of a Tegra (`onnx-cuda`, which falls back to the
/// CPU), else on the CPU (`onnx`).
pub fn auto_backend(soc: &str, detector_path: Option<&str>, has_hailo: bool) -> &'static str {
    let is_file = |ext: &str| {
        detector_path
            .and_then(|p| Path::new(p).extension())
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    };
    let npu_file = !is_file("onnx");
    let rknn_board = rknn_platform(soc).is_some();
    if is_file("hef") || (npu_file && has_hailo && !(rknn_board && is_file("rknn"))) {
        "hailo"
    } else if npu_file && rknn_board {
        "rknn"
    } else if soc.to_lowercase().contains("tegra") {
        "onnx-cuda"
    } else {
        "onnx"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_runs_on_a_full_drone_only() {
        let dir = tempfile::tempdir().unwrap();
        let (config, conf) = (dir.path().join("c.yaml"), dir.path().join("profile.conf"));
        let runs = |body: &str| {
            std::fs::write(&config, body).unwrap();
            engine_runs(&config, &conf)
        };
        assert!(runs("agent: {profile: drone}\n"));
        assert!(!runs("agent: {profile: drone, headless: true}\n"));
        assert!(!runs("agent: {profile: ground_station}\n"));
        assert!(!runs("agent: {profile: workstation}\n"));
        // `auto` is what the sentinel says.
        assert!(runs("agent: {profile: auto}\n"));
        std::fs::write(&conf, "profile: ground_station\n").unwrap();
        assert!(!runs("agent: {profile: auto}\n"));
    }

    #[test]
    fn auto_follows_the_soc_the_board_probe_names() {
        for (soc, want) in [
            ("RK3582", "rknn"),
            ("RK3588S2", "rknn"),
            ("RK3576", "rknn"),
            // No model is built for these NPUs.
            ("RK3566", "onnx"),
            ("Allwinner A733", "onnx"),
            ("BCM2712", "onnx"),
            ("Tegra Orin", "onnx-cuda"),
            ("unknown", "onnx"),
        ] {
            assert_eq!(auto_backend(soc, None, false), want, "{soc}");
        }
    }

    #[test]
    fn an_onnx_detector_never_goes_to_the_npu() {
        assert_eq!(auto_backend("RK3588", Some("/m/p.onnx"), false), "onnx");
        assert_eq!(auto_backend("RK3588", Some("/m/p.rknn"), false), "rknn");
        assert_eq!(
            auto_backend("Tegra Orin", Some("/m/p.onnx"), false),
            "onnx-cuda"
        );
    }

    #[test]
    fn an_attached_hailo_runs_every_detector_it_can_load() {
        assert_eq!(auto_backend("BCM2712", None, true), "hailo");
        assert_eq!(auto_backend("BCM2712", Some("/m/p.hef"), true), "hailo");
        assert_eq!(auto_backend("BCM2712", Some("/m/p.ONNX"), true), "onnx");
        assert_eq!(auto_backend("RK3588", Some("/m/p.rknn"), true), "rknn");
        assert_eq!(auto_backend("RK3588", Some("/m/p.hef"), true), "hailo");
        assert_eq!(auto_backend("BCM2712", Some("/m/p.hef"), false), "hailo");
    }

    #[test]
    fn the_soc_comes_from_the_board_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.json");
        assert_eq!(board_soc(&path), None);
        std::fs::write(&path, r#"{"name": "ROCK 5C Lite", "soc": "RK3582"}"#).unwrap();
        assert_eq!(board_soc(&path).as_deref(), Some("RK3582"));
        std::fs::write(&path, r#"{"soc": "unknown"}"#).unwrap();
        assert_eq!(board_soc(&path), None);
    }
}
