//! A Raspberry Pi ribbon camera in the `cameras[]` list: where its picture
//! settings come from, and whether the vision engine can capture it.
//!
//! The installer gives a Pi 5's ribbon camera to the vision engine by listing
//! it as the captured primary. The operator's settings pages still write the
//! single-camera block (`video.camera`), so that block stays the home of the
//! picture settings: the entry takes from it every one it does not set itself,
//! for every reader alike.
//!
//! The engine cannot deliver every picture the video service can. An entry it
//! cannot capture as configured is left to the video service, which opens the
//! camera itself, as it does with no list.

use serde_norway::Value;

use super::{check_entry, key, CameraTrigger, CaptureCamera, CaptureFormat, MAX_KEYFRAME_INTERVAL};
use crate::camera_source::csi_camera_index;

/// The row alignment of a ribbon camera's raw frames: at any other width its
/// rows are padded, and a frame read as packed rows would shear.
const ROW_ALIGN: u32 = 64;

/// The settings a listed camera shares with the single-camera block.
const PICTURE_KEYS: [&str; 10] = [
    "codec",
    "width",
    "height",
    "fps",
    "bitrate_kbps",
    "rotation",
    "hflip",
    "vflip",
    "encoder",
    "keyframe_interval",
];

impl CaptureCamera {
    /// The camera index when this is a ribbon camera.
    pub fn ribbon_index(&self) -> Option<u32> {
        csi_camera_index(&self.source)
    }

    /// Why the vision engine cannot capture this camera as configured, in
    /// plain words; `None` when it can.
    pub fn capture_refusal(&self) -> Option<String> {
        self.ribbon_index()?;
        let (w, h) = (self.width, self.height);
        if w == 0 || !w.is_multiple_of(ROW_ALIGN) {
            return Some(format!(
                "a ribbon camera's width must be a multiple of {ROW_ALIGN}, not {w}"
            ));
        }
        if h == 0 || !h.is_multiple_of(2) {
            return Some(format!(
                "a ribbon camera's height must be an even number, not {h}"
            ));
        }
        if self.fps == 0 {
            return Some("a ribbon camera's fps must be at least 1".to_string());
        }
        if !matches!(self.rotation, 0 | 180) {
            return Some(format!(
                "a ribbon camera can only be rotated by 0 or 180 degrees, not {}",
                self.rotation
            ));
        }
        if self.format != CaptureFormat::Yuv420p {
            return Some("a ribbon camera's format must be yuv420p".to_string());
        }
        if self.trigger != CameraTrigger::None {
            return Some("a ribbon camera cannot be joined to a trigger".to_string());
        }
        None
    }

    /// Whether the vision engine, where it runs, owns this camera.
    pub fn engine_captures(&self) -> bool {
        self.capture && self.enabled && self.capture_refusal().is_none()
    }
}

/// The primary `entry` with the picture settings it leaves out taken from the
/// single-camera block `camera`. Only a captured ribbon camera is completed;
/// any other entry, and one the block's values would make invalid, is returned
/// as it is.
///
/// A source the operator picked in the block since (anything but the plain
/// `csi` every node starts with) replaces the entry's; one that is no ribbon
/// camera also ends the capture.
pub(super) fn complete(entry: Value, camera: Option<&Value>) -> Value {
    let captured = entry.get("capture").and_then(Value::as_bool) == Some(true);
    let source = entry.get("source").and_then(Value::as_str).unwrap_or("csi");
    if !captured || csi_camera_index(source).is_none() {
        return entry;
    }
    let mut full = entry.clone();
    let (Some(map), Some(camera)) = (full.as_mapping_mut(), camera) else {
        return entry;
    };
    for name in PICTURE_KEYS {
        let Some(value) = camera.get(name).filter(|v| !v.is_null()) else {
            continue;
        };
        if map.get(name).is_some_and(|v| !v.is_null()) {
            continue;
        }
        // The block holds a longer interval at the ceiling; an entry with one
        // is invalid.
        let value = match value.as_u64() {
            Some(n) if name == "keyframe_interval" => n.min(MAX_KEYFRAME_INTERVAL.into()).into(),
            _ => value.clone(),
        };
        map.insert(key(name), value);
    }
    let picked = camera.get("source").and_then(Value::as_str).map(str::trim);
    if let Some(picked) = picked.filter(|s| !s.is_empty() && *s != "csi") {
        map.insert(key("source"), key(picked));
        if csi_camera_index(picked).is_none() {
            map.insert(key("capture"), Value::Bool(false));
        }
    }
    match check_entry(&full) {
        Ok(_) => full,
        Err(e) => {
            super::warn_once(format!(
                "video.camera is not used for the ribbon camera: {e}"
            ));
            entry
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{camera_entries, declared_cameras_from};
    use super::*;

    const ENTRY: &str = "cameras:\n  - id: main\n    role: primary\n    source: csi\n    capture: true\n    format: yuv420p\n";

    fn first(text: &str) -> CaptureCamera {
        let mut entries = camera_entries(text);
        assert!(entries.invalid.is_empty(), "{:?}", entries.invalid);
        let (_, raw, c) = entries.valid.remove(0);
        // The raw entry the other readers deserialize says the same.
        assert_eq!(check_entry(&raw).unwrap().rotation, c.rotation);
        c
    }

    #[test]
    fn the_entry_takes_what_it_leaves_out_from_the_single_camera_block() {
        let block = "video:\n  camera:\n    source: csi\n    width: 1920\n    height: 1080\n    fps: 25\n    rotation: 180\n    hflip: true\n    keyframe_interval: 300\n";
        let c = first(&format!("{block}{ENTRY}"));
        assert_eq!((c.width, c.height, c.fps), (1920, 1080, 25));
        assert_eq!((c.rotation, c.hflip, c.vflip), (180, true, false));
        assert!(c.engine_captures());
        let raw = &camera_entries(&format!("{block}{ENTRY}")).valid[0].1;
        assert_eq!(raw["keyframe_interval"], Value::from(30));
        // Its own value wins.
        let c = first(&format!("{block}{ENTRY}    rotation: 0\n    fps: 60\n"));
        assert_eq!((c.rotation, c.fps, c.width), (0, 60, 1920));
    }

    #[test]
    fn only_a_captured_ribbon_primary_is_completed() {
        let block = "video:\n  camera:\n    width: 640\n    height: 480\n";
        for entry in [
            ENTRY.replace("capture: true", "capture: false"),
            ENTRY.replace("source: csi", "source: /dev/video0"),
        ] {
            assert_eq!(first(&format!("{block}{entry}")).width, 1280, "{entry}");
        }
        let second = format!(
            "{block}cameras:\n  - {{ id: front, role: primary, source: /dev/video0 }}\n{}",
            ENTRY
                .replace("cameras:\n", "")
                .replace("role: primary", "role: down")
        );
        assert_eq!(camera_entries(&second).valid[1].2.width, 1280);
    }

    #[test]
    fn a_source_picked_in_the_block_replaces_the_ribbon_camera() {
        let with = |source: &str| {
            first(&format!(
                "video: {{camera: {{source: '{source}'}}}}\n{ENTRY}"
            ))
        };
        assert!(with("csi").engine_captures());
        let c = with("csi:1");
        assert!(c.engine_captures() && c.ribbon_index() == Some(1));
        let c = with("/dev/video4");
        assert!(!c.engine_captures() && c.source == "/dev/video4");
    }

    #[test]
    fn a_block_with_a_bad_value_does_not_take_the_camera_down() {
        let c = first(&format!(
            "video: {{camera: {{width: wide, rotation: 180}}}}\n{ENTRY}"
        ));
        assert_eq!((c.width, c.rotation), (1280, 0));
        assert!(c.engine_captures());
    }

    #[test]
    fn a_picture_the_engine_cannot_deliver_is_refused_with_the_reason() {
        for (setting, want) in [
            ("width: 848", "multiple of 64, not 848"),
            ("height: 719", "even number, not 719"),
            ("fps: 0", "at least 1"),
            ("rotation: 90", "0 or 180 degrees, not 90"),
            ("rotation: 270", "0 or 180 degrees, not 270"),
            ("trigger: hub", "trigger"),
        ] {
            let text = format!("{ENTRY}    {setting}\n");
            let why = first(&text).capture_refusal().unwrap();
            assert!(why.contains(want), "{why}");
            assert_eq!(declared_cameras_from(&text).captured, 0, "{setting}");
        }
        let c = first(&ENTRY.replace("yuv420p", "rgb24"));
        assert!(c.capture_refusal().unwrap().contains("yuv420p"));
        // A camera on a device node takes any of these.
        let c = first(&ENTRY.replace("source: csi", "source: /dev/video0\n    width: 848"));
        assert!(c.engine_captures());
    }
}
