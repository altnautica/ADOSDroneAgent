//! The pilot's 3D world model: the voxel map Navigation publishes on seam M
//! (`nav.voxmap.v1`, [`ados_protocol::voxmap`]).
//!
//! A reader thread copies each new publication out of the map file
//! ([`VoxFeed`]) and the runtime hands it to the core
//! ([`crate::core::Pilot::on_voxmap`]), which swaps it in here: the control
//! loop never copies a map, the core stays pure, and the in-process
//! simulation hands it maps the same way. A map is used only while it is
//! live: a whole seqlock copy, tied to the local frame, whose `seq` and
//! `stamp_ns` (the newest sensor data in it) both advanced within
//! [`STALE_MS`] on the pilot's own clock. The writer publishes on a timer
//! with its last body pose, so a map whose sensors stopped keeps a fresh
//! `seq`; only its stamp shows it froze. The stamp is ADOS time of another
//! process and is compared only with the stamp held, never with the pilot's
//! clock.
//!
//! Frames: Navigation's map frame and the FC's local NED are both
//! north-aligned, so they differ by a translation, taken on every new
//! publication from the map's body pose against the vehicle's local
//! position at its arrival. Every query takes and returns local NED.
//!
//! Unknown space is never free: a voxel reads free only when the map
//! observed it free, and nothing outside the window is known.

mod query;
mod scan;
mod source;

pub use query::RayHit;
pub use scan::{ScanBin, WORLD_SCAN_BINS};
#[cfg(unix)]
pub use source::navigation_map;
pub use source::{navigation_feed, VoxFeed};

use std::sync::Arc;

use ados_protocol::pilot::SensingTier;
// A map whose `seq` or `stamp_ns` has not advanced for longer than this
// (pilot clock) is stale: the pilot flies the planar path.
use ados_protocol::voxmap::STALE_MS;
use ados_protocol::voxmap::{VoxSnapshot, VoxTier};

use crate::geo::V2;

/// A horizontal slab of the map in local down coordinates (NED, so the top
/// is the smaller value).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub top_d: f32,
    pub bottom_d: f32,
}

impl Band {
    /// The slab from `up_m` over local down position `d` to `down_m` under
    /// it, its bottom cut `ground_reject_m` over the ground at local down
    /// `ground_d` when that is known. `None` when the cut leaves nothing.
    pub fn around(
        d: f32,
        up_m: f32,
        down_m: f32,
        ground_d: Option<f32>,
        ground_reject_m: f32,
    ) -> Option<Self> {
        let top_d = d - up_m;
        let bottom_d = ground_d.map_or(d + down_m, |g| (d + down_m).min(g - ground_reject_m));
        (bottom_d > top_d).then_some(Self { top_d, bottom_d })
    }
}

/// A map that jumps further than this against the vehicle no longer lies
/// where a plan saw it, m.
const MOVED_M: f32 = 0.5;

/// The newest live voxel map and its tie to the local frame.
/// A clone shares the map.
#[derive(Debug, Clone, Default)]
pub struct VoxWorld {
    snap: Arc<VoxSnapshot>,
    /// Map frame minus local NED, metres; `None` until a publication
    /// arrived with the local position known.
    offset: Option<[f32; 3]>,
    /// When the map's `seq` last advanced, pilot ms.
    advanced_ms: Option<u64>,
    /// How often the map jumped against the vehicle ([`VoxWorld::epoch`]).
    epoch: u64,
}

impl VoxWorld {
    /// Take a new publication at `now_ms`, `local` the vehicle's local NED
    /// position now. A snapshot that is not whole, is malformed, repeats the
    /// `seq` held, or carries the sensor data held already (the same
    /// `stamp_ns`: a frozen map re-published with a stale body pose, which
    /// tied to the vehicle now would carry its obstacles along) is refused
    /// (`false`, `snap` untouched). A taken one is swapped in, not copied:
    /// `snap` comes back holding the previous map's buffers for the caller
    /// to reuse, or empty while a plan in the making still reads them.
    pub fn offer(&mut self, snap: &mut VoxSnapshot, local: Option<[f32; 3]>, now_ms: u64) -> bool {
        let m = &snap.meta;
        let n = m.voxel_count();
        let sane = snap.valid
            && m.res_m.is_finite()
            && m.res_m > 0.0
            && m.map_from_body.iter().all(|v| v.is_finite())
            && snap.occupancy.len() == n
            && snap.esdf_dm.len() == n;
        let stale = self.snap.valid
            && (snap.seq == self.snap.seq || snap.meta.stamp_ns == self.snap.meta.stamp_ns);
        if !sane || stale {
            return false;
        }
        let old = std::mem::replace(&mut self.snap, Arc::new(std::mem::take(snap)));
        *snap = Arc::try_unwrap(old).unwrap_or_default();
        let t = self.snap.meta.map_from_body;
        let offset = local.map(|v| [t[0] - v[0], t[1] - v[1], t[2] - v[2]]);
        if let (Some(a), Some(b)) = (self.offset, offset) {
            if (0..3).any(|k| (a[k] - b[k]).abs() > MOVED_M) {
                self.epoch += 1;
            }
        }
        self.offset = offset;
        self.advanced_ms = Some(now_ms);
        true
    }

    /// The map is whole, tied to the local frame, and advanced within
    /// [`STALE_MS`] of `now_ms`.
    pub fn live(&self, now_ms: u64) -> bool {
        self.snap.valid
            && self.offset.is_some()
            && self
                .advanced_ms
                .is_some_and(|t| now_ms.saturating_sub(t) <= STALE_MS)
    }

    /// Changes when the map jumped against the vehicle (Navigation restarted
    /// it, or corrected its pose by more than [`MOVED_M`]).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// A map has arrived at some point since start: a 3D sensor exists.
    pub fn seen(&self) -> bool {
        self.advanced_ms.is_some()
    }

    /// The sensing tier of the sensors that built the map: a map built from
    /// a planar lidar alone, or of an unknown tier, is the planar tier.
    pub fn tier(&self) -> SensingTier {
        match self.snap.meta.tier {
            VoxTier::Lidar3d => SensingTier::Lidar3d,
            VoxTier::Depth => SensingTier::Depth,
            VoxTier::Camera => SensingTier::Camera,
            VoxTier::Planar | VoxTier::Unknown => SensingTier::Planar,
        }
    }

    /// The map is live and of a 3D tier: it is the obstacle source.
    pub fn live_3d(&self, now_ms: u64) -> bool {
        self.live(now_ms) && self.tier() != SensingTier::Planar
    }

    /// The FC's local estimate stepped by `d` (an EKF position reset) while
    /// the vehicle stayed put: the map stays where it is in the world.
    pub fn shift(&mut self, d: V2) {
        if let Some(o) = self.offset.as_mut() {
            o[0] -= d[0];
            o[1] -= d[1];
        }
    }

    /// The map held, live or not.
    pub fn snapshot(&self) -> &VoxSnapshot {
        &self.snap
    }

    /// Local NED point `p` in continuous window voxel coordinates.
    fn to_window(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        let o = self.offset?;
        let m = &self.snap.meta;
        self.snap
            .valid
            .then(|| [0, 1, 2].map(|a| (p[a] + o[a]) / m.res_m - m.origin_cell[a] as f32))
    }

    /// The local NED horizontal centre of window column `(i, j)`.
    fn column_centre(&self, i: i64, j: i64) -> V2 {
        let o = self.offset.unwrap_or_default();
        let m = &self.snap.meta;
        [
            (m.origin_cell[0] as f32 + i as f32 + 0.5) * m.res_m - o[0],
            (m.origin_cell[1] as f32 + j as f32 + 0.5) * m.res_m - o[1],
        ]
    }
}

#[cfg(test)]
mod tests;
