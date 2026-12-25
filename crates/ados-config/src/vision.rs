//! Which inference backend `vision.backend: auto` means on this board.
//!
//! The one resolver the vision engine, the model cache and the installer
//! share. It reads the SoC the board probe published (`board.json`), so every
//! process picks the same backend for the same board.

use std::path::Path;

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

/// The backend `auto` resolves to for a board's `soc` and the configured
/// detector file. A board with an RKNN NPU runs the accelerator sidecar
/// (`rknn`), except for an `.onnx` detector, which the NPU cannot load. Every
/// other board runs ONNX: on the CUDA GPU of a Tegra (`onnx-cuda`, which falls
/// back to the CPU), else on the CPU (`onnx`).
pub fn auto_backend(soc: &str, detector_path: Option<&str>) -> &'static str {
    let onnx_file = detector_path
        .and_then(|p| Path::new(p).extension())
        .is_some_and(|e| e.eq_ignore_ascii_case("onnx"));
    if !onnx_file && rknn_platform(soc).is_some() {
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
            assert_eq!(auto_backend(soc, None), want, "{soc}");
        }
    }

    #[test]
    fn an_onnx_detector_never_goes_to_the_npu() {
        assert_eq!(auto_backend("RK3588", Some("/m/p.onnx")), "onnx");
        assert_eq!(auto_backend("RK3588", Some("/m/p.rknn")), "rknn");
        assert_eq!(auto_backend("Tegra Orin", Some("/m/p.onnx")), "onnx-cuda");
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
