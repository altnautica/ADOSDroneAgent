//! The geofence as the planners see it: space outside it is occupied, so no
//! way round something leads through it.

use std::f32::consts::FRAC_1_SQRT_2;

use crate::geo::{self, V2};

/// The disk round home a route stays in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fence {
    home: V2,
    r: f32,
}

impl Fence {
    /// The fence `max_dist` round `home` for a vehicle at `from`. Already
    /// outside it, the vehicle may go no further out than it is.
    pub fn new(home: V2, max_dist: f32, from: V2) -> Self {
        Self {
            home,
            r: max_dist.max(geo::dist(from, home)),
        }
    }

    /// Every point of the square cell of `edge` m centred at `p` lies
    /// outside (the point itself for an `edge` of 0).
    pub fn outside(&self, p: V2, edge: f32) -> bool {
        geo::dist(p, self.home) > self.r + edge * FRAC_1_SQRT_2 + 1e-3
    }

    /// `p`, or the point of the fence toward it when it lies outside.
    pub fn inside(&self, p: V2) -> V2 {
        geo::add(self.home, geo::clamp_len(geo::sub(p, self.home), self.r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fence_grows_to_a_vehicle_already_outside_it_and_no_further() {
        let f = Fence::new([0.0, 0.0], 20.0, [5.0, 0.0]);
        assert!(!f.outside([20.0, 0.0], 0.0) && f.outside([20.1, 0.0], 0.0));
        assert!(!f.outside([20.1, 0.0], 0.25), "part of the cell is inside");
        assert!(geo::dist(f.inside([60.0, 0.0]), [20.0, 0.0]) < 1e-3);
        let f = Fence::new([0.0, 0.0], 20.0, [0.0, 25.0]);
        assert!(!f.outside([0.0, 24.9], 0.0) && f.outside([0.0, 25.1], 0.0));
    }
}
