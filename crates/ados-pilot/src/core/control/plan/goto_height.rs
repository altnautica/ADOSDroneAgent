//! The height a goto flies at. The planners route on one level, the one the
//! sensors see: a goto to another height climbs first, flies level at the
//! higher of the two, and goes down only near its target, so it never slants
//! through a roof or a crown between them.

use super::super::limiter::clamp_d;
use super::super::FLOOR_AGL_M;
use crate::core::Pilot;
use crate::geo;

/// A target no further than this above or below is flown to level, m.
const LEVEL_M: f32 = 1.0;
/// The climb is done this near its top, m.
const CLIMBED_M: f32 = 0.3;
/// The way down starts this near the target, horizontally, m; pushed out to
/// twice that, the goto goes on level from the height it is at.
const NEAR_M: f32 = 2.0;
/// A target that moved less than this keeps the plan flown toward it, m.
const RETARGET_M: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Leg {
    Climb,
    Cruise,
    Descend,
}

/// A goto's height, from leg to leg (local down, m).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::core) struct GotoHeight {
    target: [f32; 3],
    cruise_d: f32,
    leg: Leg,
}

impl GotoHeight {
    fn new(target: [f32; 3], d: f32) -> Self {
        let below = target[2] - d > LEVEL_M;
        Self {
            target,
            cruise_d: if below { d } else { target[2] },
            leg: Leg::Cruise,
        }
    }

    /// The target moved a little: the same leg goes on.
    fn retarget(&mut self, target: [f32; 3]) {
        self.cruise_d = if self.cruise_d == self.target[2] {
            target[2]
        } else {
            self.cruise_d.min(target[2])
        };
        self.target = target;
    }

    /// The vehicle at `d`, `dist` from the target horizontally, may climb to
    /// `reach_d` at most of the way to the cruise height.
    fn step(&mut self, d: f32, reach_d: f32, dist: f32) {
        let gap = d - reach_d;
        self.leg = match self.leg {
            Leg::Climb if gap > CLIMBED_M => Leg::Climb,
            Leg::Descend if dist <= 2.0 * NEAR_M => Leg::Descend,
            Leg::Descend => {
                self.cruise_d = self.target[2].min(d);
                Leg::Cruise
            }
            _ if gap > LEVEL_M => Leg::Climb,
            _ if dist <= NEAR_M => Leg::Descend,
            _ => Leg::Cruise,
        };
    }

    fn d(&self) -> f32 {
        match self.leg {
            Leg::Descend => self.target[2],
            Leg::Climb | Leg::Cruise => self.cruise_d,
        }
    }
}

impl Pilot {
    /// Aim the goto at `target`. The plan and the routes toward another
    /// place are dropped: the vehicle stops on the goal limits until a plan
    /// leads to the new one, it never flies on toward the old.
    pub(in crate::core) fn aim_goto(&mut self, target: [f32; 3]) {
        let old = self
            .goto
            .filter(|_| self.owner() == ados_protocol::pilot::Owner::Goto);
        let near = old.is_some_and(|g| {
            geo::dist([g[0], g[1]], [target[0], target[1]]) < RETARGET_M
                && (g[2] - target[2]).abs() <= LEVEL_M
        });
        if near {
            if let Some(h) = self.goto_height.as_mut() {
                h.retarget(target);
            }
        } else {
            self.plans.drop_routes();
            self.goto_height = None;
        }
        self.goto = Some(target);
    }

    /// The height the goto to `target` flies at now (local down), and
    /// whether it still climbs there, standing where it is. The climb ends
    /// where the ceiling or leaves overhead hold it; past them it goes on.
    pub(in crate::core::control) fn goto_level(
        &mut self,
        target: [f32; 3],
        pos: [f32; 3],
        now_ms: u64,
    ) -> (f32, bool) {
        // A step of the FC's estimate moves the target: a new start.
        let mut h = self
            .goto_height
            .filter(|h| h.target == target)
            .unwrap_or_else(|| GotoHeight::new(target, pos[2]));
        let lim = self.limits_now(now_ms);
        let ceil = self
            .vertical_bounds(lim.v_up, lim.v_down, None, true, now_ms)
            .ceil;
        let agl = self.agl(now_ms);
        let (reach_d, _) = clamp_d(h.cruise_d, 0.0, pos[2], agl, FLOOR_AGL_M, ceil);
        let end = super::inside_fence(
            [target[0], target[1]],
            self.fc.home_ne(),
            self.settings.pilot.max_dist(),
        );
        let climbed = h.leg == Leg::Climb;
        h.step(pos[2], reach_d, geo::dist([pos[0], pos[1]], end));
        let climbs = h.leg == Leg::Climb;
        if climbed && !climbs {
            // Nothing was planned on the way up.
            self.plan_ms = 0;
        }
        self.goto_height = Some(h);
        (h.d(), climbs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goto_climbs_first_cruises_level_then_goes_down_at_its_target() {
        // Up from 5 m to 12 m, 30 m away.
        let mut h = GotoHeight::new([30.0, 0.0, -12.0], -5.0);
        for d in [-5.0, -8.0, -11.5] {
            h.step(d, -12.0, 30.0);
            assert_eq!((h.leg, h.d()), (Leg::Climb, -12.0), "at {d}");
        }
        h.step(-11.8, -12.0, 30.0);
        assert_eq!((h.leg, h.d()), (Leg::Cruise, -12.0));
        // A little sag on the way stops nothing.
        h.step(-11.4, -12.0, 15.0);
        assert_eq!(h.leg, Leg::Cruise);
        // Down from 12 m to 5 m: level all the way there.
        let mut h = GotoHeight::new([30.0, 0.0, -5.0], -12.0);
        for dist in [30.0, 10.0, 2.1] {
            h.step(-12.0, -12.0, dist);
            assert_eq!((h.leg, h.d()), (Leg::Cruise, -12.0), "{dist} m off");
        }
        h.step(-12.0, -12.0, 1.9);
        assert_eq!((h.leg, h.d()), (Leg::Descend, -5.0));
        // Pushed off a little it goes on down; far off it stays level where
        // it is.
        h.step(-9.0, -12.0, 3.5);
        assert_eq!(h.leg, Leg::Descend);
        h.step(-8.0, -12.0, 4.5);
        assert_eq!((h.leg, h.d()), (Leg::Cruise, -8.0));
    }

    #[test]
    fn a_climb_held_by_the_ceiling_goes_on_level_and_climbs_past_it() {
        let mut h = GotoHeight::new([30.0, 0.0, -12.0], -5.0);
        h.step(-5.0, -5.0, 30.0);
        assert_eq!(h.leg, Leg::Cruise, "leaves overhead");
        h.step(-5.0, -12.0, 25.0);
        assert_eq!(h.leg, Leg::Climb, "past them");
    }

    #[test]
    fn a_nearby_target_height_is_flown_to_level() {
        let mut h = GotoHeight::new([30.0, 0.0, -5.6], -5.0);
        h.step(-5.0, -5.6, 30.0);
        assert_eq!((h.leg, h.d()), (Leg::Cruise, -5.6));
        // Moved a little: the leg goes on toward the new height.
        h.retarget([31.0, 0.0, -5.8]);
        assert_eq!((h.leg, h.d()), (Leg::Cruise, -5.8));
    }
}
