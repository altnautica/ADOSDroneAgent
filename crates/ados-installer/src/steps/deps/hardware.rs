//! Packages a particular radio or camera needs, installed best-effort: their
//! names differ between distributions, and a node without the hardware loses
//! nothing when they are missing.

use std::path::Path;

use ados_term::exec;
use ados_term::progress::ProgressSink;

use super::apt_install;
use crate::steps::npu_provision::read_board_identity;
use crate::steps::wfb_ng::on_path;

/// The firmware the MT7921 family of USB Wi-Fi adapters loads. The kernel also
/// takes it compressed.
const MT7921_FIRMWARE: &str = "mediatek/WIFI_MT7961_patch_mcu_1_2_hdr.bin";

/// The packages that carry [`MT7921_FIRMWARE`]: Debian 13, Debian 12, Ubuntu.
const MT7921_PACKAGES: [&str; 3] = [
    "firmware-mediatek",
    "firmware-misc-nonfree",
    "linux-firmware",
];

/// Whether `file` is under `root`, plain or compressed.
fn firmware_present(root: &Path, file: &str) -> bool {
    ["", ".xz", ".zst"]
        .iter()
        .any(|ext| root.join(format!("{file}{ext}")).exists())
}

/// Install the hotspot adapters' firmware when the image lacks it, then reload
/// the driver: one plugged in before the firmware came has already given up.
pub(super) fn install_access_point_firmware(sink: &ProgressSink) {
    let present = || firmware_present(Path::new("/lib/firmware"), MT7921_FIRMWARE);
    if present() {
        return;
    }
    for package in MT7921_PACKAGES {
        let _ = apt_install(&[package], false, sink);
        if present() {
            tracing::info!(package, "installed the hotspot adapter firmware");
            let _ = exec::run("modprobe", &["-r", "mt7921u"]);
            let _ = exec::run("modprobe", &["mt7921u"]);
            return;
        }
    }
    tracing::warn!("no package carries the MT7921 Wi-Fi firmware; such an adapter will not start");
}

/// Install the Raspberry Pi camera tools on a Raspberry Pi without them: a
/// ribbon camera is found with `rpicam-hello` and read with `rpicam-vid`.
pub(super) fn install_ribbon_camera_tools(sink: &ProgressSink) {
    let board = read_board_identity().to_ascii_lowercase();
    if !board.contains("raspberry") || on_path("rpicam-vid") {
        return;
    }
    let _ = apt_install(&["rpicam-apps-lite"], false, sink);
    if !on_path("rpicam-vid") {
        tracing::warn!("rpicam-vid is not installed; a ribbon camera cannot be read");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_firmware_counts() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!firmware_present(dir.path(), MT7921_FIRMWARE));
        std::fs::create_dir(dir.path().join("mediatek")).unwrap();
        std::fs::write(dir.path().join(format!("{MT7921_FIRMWARE}.zst")), "").unwrap();
        assert!(firmware_present(dir.path(), MT7921_FIRMWARE));
    }
}
