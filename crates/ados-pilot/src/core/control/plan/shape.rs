//! One tick of a goal's horizontal flight on the shaped reference, inside
//! the final limiter ([`super::super::limiter`]).

use super::super::limiter::{finite, Motion, NeAsk};
use super::super::motion_ref::{
    leash_within, MotionRef, ASK_SMOOTH_S, REF_LEASH_M, SHAPER_REPORT_MPS,
};
use super::super::subject_guard::Subject;
use super::super::FC_POS_GAIN;
use super::bounds::inside_fence;
use crate::core::trace::{Ask, Tick};
use crate::core::{limit, Pilot};
use crate::geo::{self, V2};
use crate::model::{GoalLimits, HOLD_CAPTURE_MPS};
use crate::planner::TrajRef;

/// What one shaped tick is flown within.
pub(super) struct Shape {
    pub pos: V2,
    pub dt: f32,
    pub gl: GoalLimits,
    pub v_cap: f32,
    pub speed_by: u16,
    pub capped: bool,
    pub home: V2,
    pub max_dist: f32,
    /// The subject a skill's goal names, for the subject brake.
    pub subject: Option<Subject>,
    /// The committed trajectory's reference this tick, while the
    /// trajectory planner flies the goal.
    pub traj: Option<TrajRef>,
}

impl Pilot {
    /// One shaped tick toward `want`: the limiter's soft pass slows it on
    /// the goal profile first ([`Pilot::limit_soft`]), the shaper holds its
    /// acceleration and jerk, then the speed cap and the limiter
    /// ([`Pilot::limit_goal`]) cut what it flies at once. Moves the
    /// reference point on the velocity flown and returns it. A trajectory
    /// the planner flies ([`Shape::traj`]) is the shaped motion itself:
    /// while nothing has changed its velocity, the reference takes its state
    /// as it is (no smoothing, no shaper); once something has, the shaper
    /// flies on from the reference.
    pub(super) fn fly_shaped(
        &mut self,
        r: &mut MotionRef,
        want: V2,
        s: &Shape,
        limits: &mut u16,
        now_ms: u64,
    ) -> V2 {
        // Smoothed first, so a goal reversing at its update rate does not
        // make the shaper wander; the limiter then cuts the smoothed ask.
        let want = finite(want);
        r.ask = match s.traj {
            Some(_) => want,
            None => geo::add(
                r.ask,
                geo::scale(geo::sub(want, r.ask), (s.dt / ASK_SMOOTH_S).min(1.0)),
            ),
        };
        let subject = s.subject.as_ref();
        let (want, by) = self.limit_soft(r.ask, subject, s.gl.a_h, s.v_cap, now_ms);
        *limits |= by;
        let on_traj = s.traj.filter(|t| geo::dist(want, t.v) < 1e-3);
        let mut v = match on_traj {
            Some(t) => {
                r.sh.v = t.v;
                r.sh.a = t.a;
                t.v
            }
            None => r.sh.track(want, &s.gl.shape(), s.dt),
        };
        if geo::dist(v, want) > SHAPER_REPORT_MPS {
            *limits |= limit::SHAPER;
        }
        if geo::norm(v) > s.v_cap + 1e-3 {
            // A speed cap that came on mid-flight holds at once.
            v = geo::clamp_len(v, s.v_cap);
            r.sh.reset(v);
            *limits |= s.speed_by;
        }
        // Capped, the FC's pull toward the reference adds only what the cap
        // leaves: the reference may lead or trail the vehicle by that slack.
        let slack = if s.capped {
            (s.v_cap - geo::norm(v)) / FC_POS_GAIN
        } else {
            REF_LEASH_M
        };
        let next = on_traj.map_or(geo::add(r.p, geo::scale(v, s.dt)), |t| t.p);
        let mut p = leash_within(next, s.pos, slack.clamp(0.0, REF_LEASH_M));
        let ask = NeAsk {
            v: geo::add(v, geo::scale(geo::sub(p, s.pos), FC_POS_GAIN)),
            v_cap: s.v_cap,
            subject,
            a_up: s.gl.a_h,
            dt: s.dt,
        };
        if let Some(cut) = self.limit_goal(&ask, v, want, limits, now_ms) {
            // At the vehicle's own position the FC's position loop adds
            // nothing: it flies the cut velocity.
            if geo::norm(ask.v) > s.v_cap + 1e-3 && geo::norm(cut) > s.v_cap - 1e-3 {
                *limits |= s.speed_by;
            }
            v = cut;
            p = s.pos;
            r.cut(p, v);
        }
        let inside = inside_fence(p, s.home, s.max_dist);
        if geo::dist(inside, p) > 1e-3 {
            *limits |= limit::GEOFENCE;
            p = inside;
        }
        r.p = p;
        if s.capped {
            self.cap_flown(v, now_ms);
        } else {
            self.cap_vel = None;
        }
        v
    }

    /// Inside the hard-stop distance: hold where the vehicle stopped, a
    /// safety hold that is not shaped. What the limiter answers to standing
    /// still (the push out of the margin, backing away from a person) moves
    /// the hold: a fast one flies from the vehicle's own position, a slow
    /// one walks the hold point.
    pub(super) fn hard_stop_hold(
        &mut self,
        pos: [f32; 3],
        yaw: f32,
        ask: Ask,
        s: &Shape,
        now_ms: u64,
    ) {
        // A shaped stop's hold point is its reference, which may lead the
        // vehicle by up to the leash: the hard stop holds where the vehicle
        // is, at the hold's altitude.
        if self.drop_goal_ref() {
            if let Some(h) = self.plan_hold.as_mut() {
                h[0] = pos[0];
                h[1] = pos[1];
            }
        }
        // The motion toward the obstacle stops at once; the push back out
        // builds from the velocity sent at the profile's acceleration, so it
        // does not swing the copter the other way at its lean limit.
        let still = NeAsk {
            v: [0.0; 2],
            v_cap: s.v_cap,
            subject: s.subject.as_ref(),
            a_up: self.limits_now(now_ms).a_h,
            dt: s.dt,
        };
        let out = self.limit_ne(&still, now_ms);
        let yaw = self.guard_turn(s.pos, yaw, now_ms).unwrap_or(yaw);
        let mut hold = *self.plan_hold.get_or_insert(pos);
        let mut vel = [0.0; 3];
        if geo::norm(out.v) >= HOLD_CAPTURE_MPS {
            // Horizontal only: the hold keeps its altitude.
            hold = [pos[0], pos[1], hold[2]];
            vel = [out.v[0], out.v[1], 0.0];
            self.plan_hold = Some(hold);
        } else if geo::norm(out.v) > 1e-3 {
            hold[0] += out.v[0] * s.dt;
            hold[1] += out.v[1] * s.dt;
            self.plan_hold = Some(hold);
        }
        if s.capped {
            self.cap_flown(out.v, now_ms);
        }
        self.setpoint = Some(hold);
        let pull = geo::scale(geo::sub([hold[0], hold[1]], s.pos), FC_POS_GAIN);
        self.command = Some(Tick::hold(
            now_ms,
            ask,
            geo::add([vel[0], vel[1]], pull),
            vel,
            [0.0; 2],
            limit::HARD_STOP | out.by,
        ));
        self.send(
            Motion::Hold {
                p: hold,
                v: vel,
                yaw,
            },
            now_ms,
        );
        // A walked hold sends no velocity: the push still builds from what
        // the limiter answered.
        self.sent_ne = Some((out.v, now_ms));
    }
}
