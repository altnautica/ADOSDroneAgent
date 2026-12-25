//! The limiter's vertical bounds, for every owner: a stop short of the floor
//! and the ceiling from the speed flown, no climb into leaves seen overhead,
//! no descent onto a person, none into another aircraft of the swarm either
//! way, and no descent by an autonomous owner while the height above the
//! ground is unknown.

use super::super::subject_guard::Subject;
use super::super::{room_cap, FLOOR_AGL_M};
use crate::core::Pilot;
use crate::geo;
use crate::obstacles::{OVER_HEAD_M, PERSON_H_M};

/// `hold_reason` while a descent waits for the height above the ground.
pub const HOLD_HEIGHT_UNKNOWN: &str = "height-unknown";
/// `hold_reason` while a descent waits for a person to move away.
pub const HOLD_PERSON_NEAR: &str = "person-near";
/// `hold_reason` while a descent waits for an aircraft of the swarm under the
/// vehicle to move away.
pub const HOLD_AIRCRAFT_NEAR: &str = "aircraft-near";
/// Leaves within this of the vehicle's own radius lie over it, m.
const OVERHEAD_ROOM_M: f32 = 0.3;
/// A Land repeated within this of the tick somebody last held the descent
/// lands anyway, ms.
const REPEAT_MS: u64 = 1_000;
/// A goal this far under a held height asks to descend, m.
const ASKS_DOWN_M: f32 = 0.1;

/// The vertical bounds' memory across ticks.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::core) struct VerticalGuard {
    /// The down position a goal's setpoint may not go under while its
    /// descent is held: the highest one flown since.
    held_d: Option<f32>,
    /// The down position a goal's setpoint was last sent at.
    goal_d: Option<f32>,
    /// When a person or an aircraft last held a landing's descent.
    near_ms: Option<u64>,
    /// The operator asked to land all the same.
    land_over: bool,
}

impl VerticalGuard {
    /// The FC's estimate stepped `d` down (an EKF reset).
    pub fn rebase(&mut self, d: f32) {
        for h in [self.held_d.as_mut(), self.goal_d.as_mut()]
            .into_iter()
            .flatten()
        {
            *h += d;
        }
    }

    /// No goal flew this tick: the next one's height starts afresh.
    pub fn no_goal(&mut self) {
        self.held_d = None;
        self.goal_d = None;
    }

    /// No landing: the next one is held for whoever is near again.
    pub fn no_landing(&mut self) {
        self.near_ms = None;
        self.land_over = false;
    }
}

/// The vertical bounds in force.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::core::control) struct Bounds {
    /// The fastest climb and descent, m/s.
    pub up: f32,
    pub down: f32,
    /// The highest height above ground to climb to, m.
    pub ceil: f32,
    /// Why no descent is allowed, if none is.
    pub held: Option<&'static str>,
}

impl Bounds {
    /// Down velocities (NED), the climb first.
    pub fn vd(&self) -> (f32, f32) {
        (-self.up, self.down)
    }
}

impl Pilot {
    /// The bounds on a climb at `up` and a descent at `down`; `subject` is
    /// the skill's own, `auto` an owner no operator steers.
    pub(in crate::core::control) fn vertical_bounds(
        &self,
        up: f32,
        down: f32,
        subject: Option<&Subject>,
        auto: bool,
        now_ms: u64,
    ) -> Bounds {
        let vd = self.fc.fresh_local(now_ms).map_or(0.0, |l| l.vd);
        let a = self.profile_limits().a_v;
        let agl = self.agl(now_ms);
        let mut b = Bounds {
            up,
            down,
            ceil: self.settings.pilot.max_alt().min(
                self.pos_ne(now_ms)
                    .and_then(|p| {
                        let r = self.settings.pilot.body_radius_m() + OVERHEAD_ROOM_M;
                        self.overhead.over(p, r, now_ms)
                    })
                    .unwrap_or(f32::INFINITY),
            ),
            held: None,
        };
        if let Some(h) = agl {
            b.up = b.up.min(room_cap(b.ceil - h, -vd, a));
            b.down = b.down.min(if self.landing {
                self.land_descent_cap(h, vd)
            } else {
                room_cap(h - FLOOR_AGL_M, vd, a)
            });
        }
        let near = self.aircraft_bounds(a, now_ms);
        b.up = b.up.min(near.up);
        let lands = self.lands_regardless();
        if !lands {
            b.down = b.down.min(near.down);
            if near.under {
                b.held = Some(HOLD_AIRCRAFT_NEAR);
            }
        }
        if self.person_below(subject, now_ms) && !lands {
            // Over a person's head there is still a way down to it.
            let over = agl.map_or(0.0, |h| h - PERSON_H_M - OVER_HEAD_M);
            b.down = b.down.min(room_cap(over, vd, a));
            if over <= 0.0 {
                b.held = Some(HOLD_PERSON_NEAR);
            }
        }
        if auto && self.height_unknown(now_ms) {
            b.down = 0.0;
            b.held = Some(HOLD_HEIGHT_UNKNOWN);
        }
        b
    }

    /// A tracked person, or the skill's own subject, is inside the distance
    /// kept from them.
    fn person_below(&self, subject: Option<&Subject>, now_ms: u64) -> bool {
        let near = subject
            .zip(self.pos_ne(now_ms))
            .is_some_and(|(s, p)| geo::dist(s.ne, p) < s.keep);
        near || self.person_near(now_ms)
    }

    /// The landing goes on though a person or an aircraft is near: the
    /// operator repeated Land, or the battery leaves no time to wait.
    fn lands_regardless(&self) -> bool {
        self.landing && (self.vertical.land_over || self.fs.low_batt_action.is_some())
    }

    /// The operator asked to land: asked again while a person or an aircraft
    /// holds the descent, it goes on.
    pub(in crate::core) fn note_land_asked(&mut self, now_ms: u64) {
        let held = self
            .vertical
            .near_ms
            .is_some_and(|t| now_ms.saturating_sub(t) <= REPEAT_MS);
        self.vertical.land_over |= held;
    }

    /// The reason a landing descending within `b` waits, remembered for a
    /// repeated Land.
    pub(in crate::core::control) fn landing_held(
        &mut self,
        b: &Bounds,
        now_ms: u64,
    ) -> Option<&'static str> {
        let held = b.held.filter(|_| self.landing);
        if matches!(held, Some(HOLD_PERSON_NEAR | HOLD_AIRCRAFT_NEAR)) {
            self.vertical.near_ms = Some(now_ms);
        }
        held
    }

    /// The setpoint down position and velocity of a goal at `goal_d` moving
    /// at `vd`, the vehicle at `d`: inside `b` and the floor. While descents
    /// are held the setpoint never goes under the highest one flown since;
    /// a goal that asks to says why in `hold_reason`.
    pub(in crate::core::control) fn goal_height(
        &mut self,
        goal_d: f32,
        vd: f32,
        d: f32,
        b: &Bounds,
        now_ms: u64,
    ) -> (f32, f32) {
        let goal_d = if goal_d.is_finite() { goal_d } else { d };
        let vd = if vd.is_finite() { vd } else { 0.0 };
        let agl = self.agl(now_ms);
        let (mut sp, vd) = clamp_d(goal_d, vd, d, agl, FLOOR_AGL_M, b.ceil);
        let mut vd = vd.clamp(-b.up, b.down);
        match b.held {
            Some(why) => {
                let held = self.vertical.held_d.or(self.vertical.goal_d).unwrap_or(d);
                if sp > held + ASKS_DOWN_M {
                    self.hold_reason = Some(why.into());
                }
                if sp > held {
                    sp = held;
                    vd = vd.min(0.0);
                }
                self.vertical.held_d = Some(sp);
            }
            None => self.vertical.held_d = None,
        }
        self.vertical.goal_d = Some(sp);
        (sp, vd)
    }
}

/// The setpoint down position and down velocity held to an AGL within
/// `[floor, ceil]`, from the vehicle's `d_now` and its height above ground.
/// A bound is held, never pushed: a vehicle already past one keeps its
/// height (it may still move back inside), so a rangefinder stuck low or
/// high never drives a climb or a descent. A down velocity the clamp cut
/// is dropped. Without a height above ground both pass through.
pub(in crate::core::control) fn clamp_d(
    goal_d: f32,
    vd: f32,
    d_now: f32,
    agl: Option<f32>,
    floor: f32,
    ceil: f32,
) -> (f32, f32) {
    let Some(a) = agl else {
        return (goal_d, vd);
    };
    let ground_d = d_now + a; // NED: the ground is below
    let (top, bottom) = (ground_d - ceil, ground_d - floor);
    let d = goal_d.min(bottom.max(d_now)).max(top.min(d_now));
    let vd = if (d > goal_d && vd < 0.0) || (d < goal_d && vd > 0.0) {
        0.0
    } else {
        vd
    };
    (d, vd)
}
