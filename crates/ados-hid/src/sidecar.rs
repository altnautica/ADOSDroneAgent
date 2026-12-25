//! On-disk sidecars under `/etc/ados`: the touch calibration file and the
//! ground-station input selection.
//!
//! `touch.calib` is owned by `ados_hmi::affine` (the matrix blob lives with the
//! math); this module re-exports its canonical path and provides the
//! `ground-station-input.json` `{primary}` persistence. Both writes are atomic
//! (unique temp sibling + fsync + rename), so a power loss mid-save never
//! half-writes the file.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Canonical touch-calibration path (`core/paths.py` `TOUCH_CALIB_PATH`).
pub const TOUCH_CALIB_PATH: &str = "/etc/ados/touch.calib";

/// Canonical ground-station input selection path (`core/paths.py`
/// `GS_INPUT_JSON`).
pub const GS_INPUT_JSON: &str = "/etc/ados/ground-station-input.json";

/// The `ground-station-input.json` payload. A single `primary` field naming
/// the input device id the ground station treats as the primary controller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundStationInput {
    /// Device id of the primary input, or `None` when unset.
    #[serde(default)]
    pub primary: Option<String>,
    /// The Settings › Controls binding document (`PUT
    /// /api/v1/ground-station/input/bindings`), `None` for the ADOS default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<crate::pilot_input::bindings::ControlsDoc>,
    /// The RC transmitter channel setup (`PUT /api/v1/ground-station/input/rc`),
    /// `None` for the spec defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rc: Option<crate::pilot_input::rc::RcSettings>,
}

impl GroundStationInput {
    /// A selection naming `primary` as the primary input.
    pub fn new(primary: impl Into<String>) -> Self {
        Self {
            primary: Some(primary.into()),
            bindings: None,
            rc: None,
        }
    }

    /// Change the primary, keeping the rest of the file.
    pub fn save_primary(path: &Path, primary: Option<String>) -> std::io::Result<()> {
        let mut cur = Self::load(path).unwrap_or(Self {
            primary: None,
            bindings: None,
            rc: None,
        });
        cur.primary = primary;
        cur.save(path)
    }

    /// Change the bindings, keeping the rest of the file.
    pub fn save_bindings(
        path: &Path,
        bindings: crate::pilot_input::bindings::ControlsDoc,
    ) -> std::io::Result<()> {
        let mut cur = Self::load(path).unwrap_or(Self {
            primary: None,
            bindings: None,
            rc: None,
        });
        cur.bindings = Some(bindings);
        cur.save(path)
    }

    /// Change the RC transmitter settings, keeping the rest of the file.
    pub fn save_rc(path: &Path, rc: crate::pilot_input::rc::RcSettings) -> std::io::Result<()> {
        let mut cur = Self::load(path).unwrap_or(Self {
            primary: None,
            bindings: None,
            rc: None,
        });
        cur.rc = Some(rc);
        cur.save(path)
    }

    /// Read the selection from `path`. Returns `None` when the file is missing
    /// or malformed; the caller then has no pinned primary.
    pub fn load(path: &Path) -> Option<GroundStationInput> {
        ados_protocol::sidecar::read_fresh_from(
            path,
            "ground-station-input",
            std::time::SystemTime::now(),
        )
        .fresh()
    }

    /// Atomically persist the selection to `path`
    /// (`ados_protocol::sidecar::write_json_atomic`), creating the parent.
    /// Compact JSON separators.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        ados_protocol::sidecar::write_json_atomic(path, self, 0o644)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ground-station-input.json");
        let sel = GroundStationInput::new("evdev-0");
        sel.save(&path).unwrap();

        let loaded = GroundStationInput::load(&path).unwrap();
        assert_eq!(loaded, sel);
        assert_eq!(loaded.primary.as_deref(), Some("evdev-0"));

        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["primary"], "evdev-0");
        // Compact separators.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(", "));
        assert!(!text.contains(": "));
        // No stray tmp.
        let stray = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".tmp"));
        assert!(!stray);
    }

    #[test]
    fn unset_primary_serializes_null() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ground-station-input.json");
        let sel = GroundStationInput {
            primary: None,
            bindings: None,
            rc: None,
        };
        sel.save(&path).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(v["primary"].is_null());
        assert_eq!(GroundStationInput::load(&path).unwrap(), sel);
    }

    #[test]
    fn load_missing_is_none() {
        assert!(
            GroundStationInput::load(Path::new("/nonexistent/ground-station-input.json")).is_none()
        );
    }

    #[test]
    fn load_malformed_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ground-station-input.json");
        std::fs::write(&path, b"not json").unwrap();
        assert!(GroundStationInput::load(&path).is_none());
    }

    #[test]
    fn path_constants_match_paths_py() {
        assert_eq!(TOUCH_CALIB_PATH, "/etc/ados/touch.calib");
        assert_eq!(GS_INPUT_JSON, "/etc/ados/ground-station-input.json");
    }
}
