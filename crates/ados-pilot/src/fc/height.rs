//! The vehicle's height as the FC's telemetry gives it: over the ground from
//! the downward rangefinder, and over home from the EKF.

use super::FcState;
use crate::ground_ref::DESCEND_SIGMA_M;

/// The downward rangefinder reads while its last valid reading is younger
/// than this.
const RANGE_FRESH_MS: u64 = 500;

impl FcState {
    /// The downward rangefinder's reading while it is fresh.
    pub fn rangefinder_agl(&self, now_ms: u64) -> Option<f32> {
        self.rangefinder
            .filter(|s| now_ms.saturating_sub(s.at_ms) < RANGE_FRESH_MS)
            .map(|s| s.v)
    }

    /// The height above the ground, metres, and where it comes from: the
    /// ground a fresh range measured (`rangefinder`), that ground held
    /// through a dropout (`held`), or the height above home when no range
    /// was valid this flight (`ekf`).
    pub fn height(&self, now_ms: u64) -> Option<(f32, &'static str)> {
        let p = self.fresh_local(now_ms)?;
        let Some(g) = self.ground else {
            return self.ekf_height(now_ms).map(|h| (h, "ekf"));
        };
        let source = match self.rangefinder_agl(now_ms) {
            Some(_) => "rangefinder",
            None => "held",
        };
        Some((g.ground_d - p.d, source))
    }

    /// The ground was measured this flight, but too far back to descend on.
    pub fn ground_lost(&self, now_ms: u64) -> bool {
        self.rangefinder_agl(now_ms).is_none()
            && self.ground.is_some_and(|g| g.sigma_m > DESCEND_SIGMA_M)
    }

    /// Height above the take-off point from the EKF (home-relative).
    pub fn ekf_height(&self, now_ms: u64) -> Option<f32> {
        let p = self.fresh_local(now_ms)?;
        let home_d = self.home_local.map(|h| h[2]).unwrap_or(0.0);
        Some(home_d - p.d)
    }
}
