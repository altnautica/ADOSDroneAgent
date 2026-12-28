//! A Raspberry Pi 5's ribbon camera, given to the vision engine.
//!
//! The engine then reads raw frames and publishes them, and the video service
//! encodes from there: one camera feeds the detector and both encodes. The
//! entry goes in only where the config names no camera, so an operator's own
//! list or source always stays, and only on a node whose vision engine runs.
//!
//! The entry sets no picture: every reader completes it from `video.camera`,
//! where the operator's size, rotation, flips, bitrate, encoder and keyframe
//! interval stay and can still be changed.

use std::path::Path;

use ados_config::camera_source::csi_camera_index;
use ados_config::store::update_config;
use ados_hal_probe::probe::cameras::DiscoveredCamera;
use serde_norway::{Mapping, Value as Yaml};

/// Whether the board string names a Raspberry Pi 5 or its compute module. Pure.
pub fn is_raspberry_pi_5(identity: &str) -> bool {
    let id = identity.to_ascii_lowercase();
    ["raspberry pi 5", "raspberry pi compute module 5", "bcm2712"]
        .iter()
        .any(|k| id.contains(k))
        || matches!(id.trim(), "rpi5" | "cm5")
}

/// Write the first of `cameras` (the ribbon cameras attached) into the config at
/// `config` as the captured primary. `Ok(true)` when it was written.
/// `profile_conf` is the node's profile sentinel.
pub(super) fn provision(
    config: &Path,
    profile_conf: &Path,
    cameras: &[DiscoveredCamera],
) -> Result<bool, String> {
    if !ados_config::vision::engine_runs(config, profile_conf) {
        return Ok(false);
    }
    let ports: Vec<u64> = cameras
        .iter()
        .filter_map(|c| c.camera_match.get("csi_port")?.as_u64())
        .collect();
    let Some(&first) = ports.iter().min() else {
        return Ok(false);
    };
    update_config(config, |root| Ok(capture_ribbon_camera(root, first)))
        .map(|write| write.value)
        .map_err(|e| format!("writing the ribbon camera config failed: {e}"))
}

/// Add the captured primary to `root`. `false` when the config already names a
/// camera, in the list or as a `video.camera.source` that is no ribbon camera.
fn capture_ribbon_camera(root: &mut Mapping, first_port: u64) -> bool {
    let listed = root
        .get("cameras")
        .and_then(Yaml::as_sequence)
        .is_some_and(|c| !c.is_empty());
    let camera = root.get("video").and_then(|v| v.get("camera"));
    let source = camera
        .and_then(|c| c.get("source"))
        .and_then(Yaml::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let port = match source.map(csi_camera_index) {
        Some(None) => return false,
        // `csi` alone is the default and names no camera in particular.
        Some(Some(n)) if n > 0 => u64::from(n),
        Some(Some(_)) | None => first_port,
    };
    if listed {
        return false;
    }
    let source = match port {
        0 => "csi".to_string(),
        n => format!("csi:{n}"),
    };
    let mut entry = Mapping::new();
    entry.insert("id".into(), "main".into());
    entry.insert("role".into(), "primary".into());
    entry.insert("source".into(), source.into());
    entry.insert("capture".into(), true.into());
    entry.insert("format".into(), "yuv420p".into());
    root.insert("cameras".into(), Yaml::Sequence(vec![entry.into()]));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_config::cameras::{camera_entries, CaptureCamera};
    use ados_hal_probe::probe::cameras::parse_rpicam_list;
    use ados_video::config::{AgentVideoConfig, CameraConfig};

    const TWO_CAMERAS: &str = "Available cameras\n-----------------\n\
        0 : imx708 [4608x2592 10-bit RGGB] (/base/axi/i2c@88000/imx708@1a)\n\
        1 : imx219 [3280x2464 10-bit RGGB] (/base/axi/i2c@80000/imx219@10)\n";

    fn provisioned(body: &str, cameras: &[DiscoveredCamera]) -> (bool, Yaml) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, body).unwrap();
        let wrote = provision(&config, &dir.path().join("profile.conf"), cameras).unwrap();
        let doc = serde_norway::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        (wrote, doc)
    }

    #[test]
    fn the_first_ribbon_camera_becomes_the_captured_primary() {
        let cameras = parse_rpicam_list(TWO_CAMERAS);
        assert_eq!(cameras.len(), 2);
        let (wrote, doc) = provisioned(
            "video:\n  camera:\n    width: 1280\n    height: 720\n    fps: 30\n",
            &cameras,
        );
        assert!(wrote);
        let want: Yaml = serde_norway::from_str(
            "- id: main\n  role: primary\n  source: csi\n  capture: true\n  format: yuv420p\n",
        )
        .unwrap();
        assert_eq!(doc["cameras"], want);
        // The second connector alone is addressed by its index.
        let (_, doc) = provisioned("video: {}\n", &cameras[1..]);
        assert_eq!(doc["cameras"][0]["source"], Yaml::from("csi:1"));
    }

    /// A drone's config from before the vision engine took ribbon cameras.
    const OLD: &str = "agent:\n  profile: drone\n  name: drone-0001\nvideo:\n  mode: wfb\n  \
        camera:\n    source: csi\n    codec: h264\n    width: 1920\n    height: 1080\n    \
        fps: 25\n    bitrate_kbps: 6000\n    rotation: 180\n    hflip: true\n    \
        encoder: software\n    keyframe_interval: 10\n  vision:\n    enabled: true\n";

    /// What the video service encodes the primary camera from, read back
    /// through its own config reader after the install step.
    fn upgraded(body: &str) -> (CameraConfig, CaptureCamera) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, body).unwrap();
        let cameras = parse_rpicam_list(TWO_CAMERAS);
        provision(&config, &dir.path().join("profile.conf"), &cameras).unwrap();
        let read = AgentVideoConfig::load_from(&config)
            .primary_camera_config(CameraConfig::load_from(&config));
        let text = std::fs::read_to_string(&config).unwrap();
        let entry = camera_entries(&text).primary().cloned();
        (read, entry.expect("a camera entry"))
    }

    #[test]
    fn an_upgraded_drone_keeps_its_picture() {
        let (video, engine) = upgraded(OLD);
        assert_eq!(video.source, "framebus://main");
        assert_eq!((video.width, video.height, video.fps), (1920, 1080, 25));
        assert_eq!((video.bitrate_kbps, video.keyframe_interval), (6000, 10));
        assert_eq!(video.encoder, "software");
        // The engine turns the picture, and the encoder leaves it alone.
        assert!(engine.engine_captures());
        assert_eq!((engine.width, engine.height, engine.fps), (1920, 1080, 25));
        assert_eq!((engine.rotation, engine.hflip), (180, true));
        assert_eq!((video.rotation, video.hflip), (0, false));
    }

    /// A picture the engine cannot deliver is still the operator's: the video
    /// service opens the camera itself, as before.
    #[test]
    fn a_picture_the_engine_cannot_deliver_is_kept() {
        let small = OLD.replace("1920", "848").replace("1080", "480");
        let (video, engine) = upgraded(&small);
        assert!(!engine.engine_captures());
        assert_eq!(video.source, "csi");
        assert_eq!((video.width, video.height, video.rotation), (848, 480, 180));
        assert!(video.hflip);
        let (video, _) = upgraded(&OLD.replace("rotation: 180", "rotation: 90"));
        assert_eq!((video.source.as_str(), video.rotation), ("csi", 90));
    }

    #[test]
    fn a_node_without_the_vision_engine_is_left_alone() {
        let cameras = parse_rpicam_list(TWO_CAMERAS);
        let lean = OLD.replace("profile: drone\n", "profile: drone\n  headless: true\n");
        let (wrote, doc) = provisioned(&lean, &cameras);
        assert!(!wrote && doc.get("cameras").is_none());
        // Switched to headless after the entry was written: still a picture.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, OLD).unwrap();
        let conf = dir.path().join("profile.conf");
        assert!(provision(&config, &conf, &cameras).unwrap());
        let text = std::fs::read_to_string(&config).unwrap();
        let lean = text.replace("profile: drone\n", "profile: drone\n  headless: true\n");
        assert_ne!(lean, text);
        std::fs::write(&config, lean).unwrap();
        let video = AgentVideoConfig::load_from(&config)
            .primary_camera_config(CameraConfig::load_from(&config));
        assert_eq!((video.source.as_str(), video.rotation), ("csi", 180));
        assert_eq!(video.bitrate_kbps, 6000);
    }

    #[test]
    fn an_operators_camera_is_never_replaced() {
        let cameras = parse_rpicam_list(TWO_CAMERAS);
        for body in [
            "cameras:\n  - id: main\n    source: /dev/video0\n",
            "video:\n  camera:\n    source: usb\n",
        ] {
            let (wrote, doc) = provisioned(body, &cameras);
            assert!(!wrote, "{body}");
            assert_eq!(doc, serde_norway::from_str::<Yaml>(body).unwrap());
        }
        // A named connector is honoured.
        let (_, doc) = provisioned("video:\n  camera:\n    source: \"csi:1\"\n", &cameras);
        assert_eq!(doc["cameras"][0]["source"], Yaml::from("csi:1"));
        // No ribbon camera, nothing written.
        assert!(!provisioned("video: {}\n", &[]).0);
    }

    #[test]
    fn only_a_pi_5_class_board_counts() {
        for id in [
            "Raspberry Pi 5 Model B Rev 1.0 raspberrypi,5-model-b brcm,bcm2712",
            "Raspberry Pi Compute Module 5 Rev 1.0",
            "rpi5",
            "cm5",
        ] {
            assert!(is_raspberry_pi_5(id), "{id}");
        }
        for id in [
            "Raspberry Pi 4 Model B Rev 1.5",
            "Radxa CM5 IO",
            "rpi4b",
            "",
        ] {
            assert!(!is_raspberry_pi_5(id), "{id}");
        }
    }
}
