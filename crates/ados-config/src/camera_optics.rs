//! What the `cameras[]` list says a camera sees and where it points: its
//! horizontal field of view and its mount pitch. A camera is **calibrated**
//! when both are set; only then may anything be ranged on it.

use serde::Deserialize;

use crate::cameras::camera_entries;

/// The id the primary camera is served under, and the only camera of a node
/// whose list is empty.
pub const PRIMARY_CAMERA_ID: &str = "main";

/// One camera's optics, as its entry states them. A value no camera can have
/// reads as unset.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraOptics {
    pub id: String,
    /// The entry with the role `primary`, else the first one: the camera the
    /// video pipeline serves as [`PRIMARY_CAMERA_ID`], and the one a gimbal
    /// carries.
    pub primary: bool,
    /// Horizontal field of view with no zoom, degrees.
    pub fov_deg: Option<f32>,
    /// Pitch from the nose, degrees; negative looks down.
    pub mount_pitch_deg: Option<f32>,
}

impl CameraOptics {
    pub fn calibrated(&self) -> bool {
        self.fov_deg.is_some() && self.mount_pitch_deg.is_some()
    }
}

/// A field of view a camera can have.
fn valid_fov(fov_deg: Option<f32>) -> Option<f32> {
    fov_deg.filter(|f| f.is_finite() && *f > 0.0 && *f < 179.0)
}

/// A pitch a mount can have.
fn valid_pitch(pitch_deg: Option<f32>) -> Option<f32> {
    pitch_deg.filter(|p| p.is_finite() && p.abs() <= 180.0)
}

/// Whether an entry with these values is calibrated: a surface that already
/// holds the entry says the same as [`camera_optics`].
pub fn is_calibrated(fov_deg: Option<f32>, mount_pitch_deg: Option<f32>) -> bool {
    valid_fov(fov_deg).is_some() && valid_pitch(mount_pitch_deg).is_some()
}

/// Every valid camera of the `cameras[]` list in `text`. The primary one is
/// listed a second time under [`PRIMARY_CAMERA_ID`] when it has another id and
/// no entry holds that one. A node with no camera listed has one uncalibrated
/// primary camera.
pub fn camera_optics(text: &str) -> Vec<CameraOptics> {
    #[derive(Default, Deserialize)]
    struct Keys {
        #[serde(default)]
        fov_deg: Option<f32>,
        #[serde(default)]
        mount_pitch_deg: Option<f32>,
    }
    let entries = camera_entries(text).valid;
    let primary = entries
        .iter()
        .position(|(_, _, c)| c.role.as_deref() == Some("primary"))
        .unwrap_or(0);
    let mut out: Vec<CameraOptics> = entries
        .into_iter()
        .enumerate()
        .map(|(i, (_, entry, c))| {
            let k: Keys = serde_norway::from_value(entry).unwrap_or_default();
            CameraOptics {
                id: c.id,
                primary: i == primary,
                fov_deg: valid_fov(k.fov_deg),
                mount_pitch_deg: valid_pitch(k.mount_pitch_deg),
            }
        })
        .collect();
    if out.iter().all(|c| c.id != PRIMARY_CAMERA_ID) {
        let served = out.get(primary).cloned().unwrap_or(CameraOptics {
            id: String::new(),
            primary: true,
            fov_deg: None,
            mount_pitch_deg: None,
        });
        out.push(CameraOptics {
            id: PRIMARY_CAMERA_ID.to_string(),
            ..served
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_id<'a>(list: &'a [CameraOptics], id: &str) -> &'a CameraOptics {
        list.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn the_primary_camera_answers_under_both_its_names() {
        let list = camera_optics(
            "cameras:\n  - { id: belly, mount_pitch_deg: -90 }\n  - { id: front, role: primary, fov_deg: 82.5, mount_pitch_deg: -20 }\n",
        );
        assert_eq!(list.len(), 3);
        for id in ["front", "main"] {
            let c = by_id(&list, id);
            assert!(c.primary && c.calibrated(), "{id}");
            assert_eq!((c.fov_deg, c.mount_pitch_deg), (Some(82.5), Some(-20.0)));
        }
        assert!(!by_id(&list, "belly").primary);
        assert!(!by_id(&list, "belly").calibrated(), "no field of view");
    }

    #[test]
    fn an_entry_named_main_keeps_its_own_values() {
        let list = camera_optics(
            "cameras:\n  - { id: front, role: primary, fov_deg: 80, mount_pitch_deg: 0 }\n  - { id: main }\n",
        );
        assert_eq!(list.len(), 2);
        assert!(!by_id(&list, "main").calibrated());
    }

    #[test]
    fn a_node_with_no_camera_listed_has_one_uncalibrated_camera() {
        for text in ["", "agent:\n  profile: drone\n", "cameras: []\n"] {
            let list = camera_optics(text);
            assert_eq!(list.len(), 1, "{text:?}");
            assert!(list[0].primary && list[0].id == "main" && !list[0].calibrated());
        }
    }

    #[test]
    fn values_no_camera_has_do_not_calibrate_one() {
        assert!(is_calibrated(Some(70.0), Some(0.0)));
        for (fov, pitch) in [
            (None, Some(0.0)),
            (Some(70.0), None),
            (Some(0.0), Some(0.0)),
            (Some(-70.0), Some(0.0)),
            (Some(180.0), Some(0.0)),
            (Some(f32::NAN), Some(0.0)),
            (Some(70.0), Some(f32::INFINITY)),
        ] {
            assert!(!is_calibrated(fov, pitch), "{fov:?} {pitch:?}");
        }
    }
}
