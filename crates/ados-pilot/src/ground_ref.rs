//! The ground under the vehicle in the FC's local frame, held through a
//! downward rangefinder's dropouts. Every valid range says where the ground
//! is; between ranges the ground stays where it was last measured while the
//! vehicle's own height moves on, and the uncertainty grows with the
//! distance flown since: ground seldom steps, but it slopes. Falling back
//! to the height above home instead would read a hill as open air and fly a
//! descent into it.

use crate::geo::{self, V2};

/// One-sigma error of the ground at a valid range, metres.
const RANGE_SIGMA_M: f32 = 0.05;
/// What each metre flown without a range adds to it, metres.
const SIGMA_PER_M: f32 = 0.05;
/// The distance flown is counted in steps this long, metres, so a hover's
/// position noise adds none.
const STEP_M: f32 = 0.5;
/// Over this one-sigma error the ground is not known well enough to descend
/// toward, metres.
pub const DESCEND_SIGMA_M: f32 = 1.0;
/// A rangefinder that read past its reach counts again only this far inside
/// it, metres.
const REACH_HYST_M: f32 = 0.5;

/// The ground as last measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundRef {
    /// Its down position (local NED), metres.
    pub ground_d: f32,
    /// Its one-sigma error, metres.
    pub sigma_m: f32,
    /// Where the distance flown is counted from.
    at_ne: V2,
}

impl GroundRef {
    /// The ground measured `range_m` under the vehicle at `pos`.
    pub fn measured(pos: [f32; 3], range_m: f32) -> Self {
        Self {
            ground_d: pos[2] + range_m,
            sigma_m: RANGE_SIGMA_M,
            at_ne: [pos[0], pos[1]],
        }
    }

    /// The vehicle flew to `ne` with no new range.
    pub fn flown(&mut self, ne: V2) {
        let d = geo::dist(ne, self.at_ne);
        if d >= STEP_M {
            self.sigma_m += SIGMA_PER_M * d;
            self.at_ne = ne;
        }
    }

    /// The local frame stepped by `d` (an EKF position reset).
    pub fn shift(&mut self, d: [f32; 3]) {
        self.ground_d += d[2];
        self.at_ne = geo::add(self.at_ne, [d[0], d[1]]);
    }
}

/// Whether a rangefinder's readings count: inside its own reach, and once
/// one was past it, only [`REACH_HYST_M`] inside it again.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RangeGate {
    out: bool,
}

impl RangeGate {
    /// Whether a reading counts, for a sensor that measures from `min_m` to
    /// `max_m`.
    pub fn admits(&mut self, reading_m: f32, min_m: f32, max_m: f32) -> bool {
        let reach = if self.out {
            max_m - REACH_HYST_M
        } else {
            max_m
        };
        self.out = reading_m > reach;
        reading_m >= min_m && !self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uncertainty_grows_with_the_distance_flown_not_with_hover_noise() {
        let mut g = GroundRef::measured([0.0, 0.0, -5.0], 5.0);
        assert_eq!(g.ground_d, 0.0);
        for k in 0..5_000 {
            g.flown([0.1 * (k % 3) as f32, 0.0]);
        }
        assert!(g.sigma_m < 0.06, "{}", g.sigma_m);
        for k in 0..=100 {
            g.flown([0.2 * k as f32, 0.0]);
        }
        assert!((g.sigma_m - 1.05).abs() < 0.03, "{}", g.sigma_m);
        g.shift([3.0, 4.0, -2.0]);
        assert_eq!(g.ground_d, -2.0);
        assert!((g.at_ne[0] - 23.0).abs() < 0.5 && g.at_ne[1] == 4.0);
    }

    #[test]
    fn a_range_past_the_reach_counts_again_only_well_inside_it() {
        let mut r = RangeGate::default();
        assert!(r.admits(11.9, 0.1, 12.0));
        assert!(!r.admits(12.1, 0.1, 12.0));
        assert!(!r.admits(11.8, 0.1, 12.0), "no flicker at the edge");
        assert!(r.admits(11.4, 0.1, 12.0));
        assert!(r.admits(11.8, 0.1, 12.0));
        assert!(!r.admits(0.05, 0.1, 12.0));
        assert!(r.admits(0.2, 0.1, 12.0), "too near is no reach lost");
    }
}
