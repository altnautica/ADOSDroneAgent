//! Where a planner-driven setpoint may be: a skill's goal carried forward
//! between its updates, and the geofence.

use ados_protocol::pilot::Goal;

use crate::geo::{self, V2};

/// A goal is carried forward on its own velocity for at most this long
/// after it arrived: past it the skill has stopped sending, and its last
/// position is the best guess.
const GOAL_CARRY_MAX_MS: u64 = 500;

/// Where a goal that arrived `since_ms` ago is now, carried forward on its
/// own velocity for at most [`GOAL_CARRY_MAX_MS`].
pub(super) fn live_goal(g: &Goal, since_ms: u64) -> V2 {
    let dt = since_ms.min(GOAL_CARRY_MAX_MS) as f32 / 1000.0;
    [g.n + g.vn * dt, g.e + g.ve * dt]
}

/// `p`, or the point on the geofence circle toward it when it lies outside.
pub(in crate::core::control) fn inside_fence(p: V2, home: V2, max_dist: f32) -> V2 {
    let rel = geo::sub(p, home);
    let d = geo::norm(rel);
    if d <= max_dist {
        return p;
    }
    geo::add(home, geo::scale(rel, max_dist / d))
}
