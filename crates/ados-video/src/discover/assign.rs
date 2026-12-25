//! Settle the discovered primary against the camera roster.
//!
//! The probe's own pick (real cameras only, CSI then USB then IP) knows
//! nothing of the `cameras[]` roster. Three roster facts override that
//! ranking: a primary leg that names its local device gets that device or none,
//! so a missing front camera is reported missing instead of a belly camera
//! going on air in its place; a device another leg names is that leg's; and a
//! device a `capture: true` camera owns is held open by the vision engine.

use super::{DiscoveredCamera, DiscoveryResult, Primary, ROLE_CAMERA};

/// The probe's ranking of camera types.
const TYPE_RANK: [&str; 3] = ["csi", "usb", "ip"];

/// Whether two device paths name the same node, following symlinks such as
/// `/dev/v4l/by-id/...`.
fn same_device(a: &str, b: &str) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// Whether a source names one local device, as opposed to a device hint
/// (`csi`, `usb`) that any camera may satisfy.
pub(crate) fn names_device(source: &str) -> bool {
    source.trim().starts_with("/dev/")
}

fn primary_of(camera: &DiscoveredCamera) -> Primary {
    Primary {
        device_path: camera.device_path.clone(),
        name: camera.name.clone(),
    }
}

impl DiscoveryResult {
    /// Settle the primary. `configured` is the primary's source, `taken` the
    /// sources of every other leg, and `declared` whether the primary is a leg
    /// of the `cameras[]` roster rather than the single-camera block.
    ///
    /// In order: the configured local device (a `/dev/` path) when the probe
    /// found it and no other leg has it. A declared primary that names a device
    /// stops there: with that device absent there is no primary. Otherwise the
    /// probe's own pick when it is free, else the next free camera in the
    /// probe's ranking. With no such camera there is no primary, so the encoder
    /// never opens a device that is another leg's.
    pub fn assign_primary(&mut self, configured: &str, taken: &[&str], declared: bool) {
        let free = |path: &str| !taken.iter().any(|t| same_device(t, path));
        let configured = configured.trim();
        if names_device(configured) {
            let found = self
                .cameras
                .iter()
                .find(|c| free(configured) && same_device(&c.device_path, configured));
            if found.is_some() || declared {
                self.primary = found.map(primary_of);
                return;
            }
        }
        if self.primary.as_ref().is_some_and(|p| free(&p.device_path)) {
            return;
        }
        self.primary = TYPE_RANK
            .iter()
            .find_map(|kind| {
                self.cameras.iter().find(|c| {
                    c.camera_type == *kind && c.hardware_role == ROLE_CAMERA && free(&c.device_path)
                })
            })
            .map(primary_of);
    }
}

#[cfg(test)]
#[path = "assign_tests.rs"]
mod tests;
