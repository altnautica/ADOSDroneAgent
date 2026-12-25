//! Planner-driven flight: a skill goal or a goto flown on the one shaped
//! reference ([`super::MotionRef`]) at the profile's goal limits, limited as
//! every owner's flight is ([`super::limiter`]).

use ados_protocol::pilot::{AvoidMode, AvoidState, GoalKind, Owner};

mod ask;
mod bounds;
mod goto_height;
mod shape;
mod traj;
mod view;
pub(in crate::core) use goto_height::GotoHeight;
pub(in crate::core) use view::FollowView;

use super::limiter::{clamp_d, Motion};
use super::{
    FC_POS_GAIN, FLOOR_AGL_M, GOTO_ARRIVE_M, HARD_STOP_FRAC, HOLD_NO_VANTAGE, HOLD_OBSTACLE_CLOSE,
};
use crate::core::trace::{Ask, Tick};
use crate::core::{limit, Pilot};
use crate::geo;
use crate::model::{limits, HOLD_CAPTURE_MPS};
pub(super) use bounds::inside_fence;
use bounds::live_goal;
use shape::Shape;

/// Least speed a commanded-velocity goal flies its detour at, m/s: its
/// velocity may point anywhere while the pilot flies around an obstacle.
const DETOUR_MIN_MPS: f32 = 1.0;

impl Pilot {
    /// `stale_hold` is last tick's hold for stale obstacle data, if any.
    pub(super) fn fly_plan(
        &mut self,
        pos: [f32; 3],
        yaw: f32,
        dt: f32,
        stale_hold: Option<[f32; 3]>,
        now_ms: u64,
    ) {
        let pos_ne = [pos[0], pos[1]];
        let (goto_d, climbing) = match (self.owner(), self.goto) {
            (Owner::Goto, Some(t)) => self.goto_level(t, pos, now_ms),
            _ => (pos[2], false),
        };
        let (goal, max_speed, goal_d, goal_yaw, subject) = match self.owner() {
            Owner::Skill => match self.skill_goal() {
                // A vantage goal faces the predicted subject unless it sets a yaw.
                Some(g) => {
                    let subject = g
                        .subject_ne
                        .or_else(|| g.vantage.as_ref().map(|v| v.predicted_ne));
                    let yaw = g.yaw.filter(|y| y.is_finite());
                    (Some(g.clone()), g.max_speed_mps, g.d, yaw, subject)
                }
                None => (None, 0.0, pos[2], None, None),
            },
            // A goto's own limit is the profile's; the nav cap holds it below.
            _ => match self.goto {
                Some(_) => (
                    None,
                    limits(self.settings.pilot.profile).v_h,
                    goto_d,
                    None,
                    None,
                ),
                None => (None, 0.0, pos[2], None, None),
            },
        };
        // The subject brake's track is kept on every tick, held or not; the
        // climb clear gives the highest setpoint down position allowed.
        let guard = self.track_subject(pos, now_ms);
        let floor_d = guard.and_then(|g| g.1);
        if let Some(why) = self.goal_data_hold(now_ms) {
            // Unknown obstacles: hold where the vehicle was when the data
            // went stale, with no push (nothing is seen to push from). The
            // goal is flown again once the scans are fresh. A safety hold:
            // it is not shaped.
            let hold = stale_hold.unwrap_or(pos);
            self.stale_hold = Some(hold);
            self.hold_reason = Some(why.into());
            self.drop_goal_ref();
            if self.speed_capped(now_ms) {
                self.cap_flown([0.0, 0.0], now_ms);
            }
            self.setpoint = Some(hold);
            let pull = geo::scale(geo::sub([hold[0], hold[1]], pos_ne), FC_POS_GAIN);
            let ask = self.held_ask(goal.as_ref(), max_speed, pos_ne, dt, now_ms);
            self.command = Some(Tick::hold(now_ms, ask, pull, [0.0; 3], [0.0; 2], 0));
            self.send(
                Motion::Hold {
                    p: hold,
                    v: [0.0; 3],
                    yaw,
                },
                now_ms,
            );
            return;
        }
        let margin = self.margin();
        let close = self
            .obstacles
            .min_raw_m(now_ms)
            .is_some_and(|d| d < HARD_STOP_FRAC * margin)
            && self.settings.pilot.avoid != AvoidMode::Off;
        let home = self.fc.home_ne();
        let max_dist = self.settings.pilot.max_dist();
        let agl = self.agl(now_ms);
        let lim = self.limits_now(now_ms);
        let subject_kept = guard.map(|g| g.0);
        let vertical =
            self.vertical_bounds(lim.v_up, lim.v_down, subject_kept.as_ref(), true, now_ms);
        if self.owner() == Owner::Goto {
            if let Some(t) = self.goto {
                // Arrival at the point the limits let it fly to: a target past
                // the fence or the ceiling is reached at the limit, once the
                // shaped approach has slowed (no stop from speed).
                let t_ne = inside_fence([t[0], t[1]], home, max_dist);
                let (t_d, _) = clamp_d(t[2], 0.0, pos[2], agl, FLOOR_AGL_M, vertical.ceil);
                let slow = self
                    .flown_goal_ref()
                    .is_none_or(|r| geo::norm(r.sh.v) < HOLD_CAPTURE_MPS);
                if geo::dist(pos_ne, t_ne) < GOTO_ARRIVE_M
                    && (pos[2] - t_d).abs() < GOTO_ARRIVE_M
                    && slow
                {
                    self.drop_goal_ref();
                    self.brake_hold(None);
                    return;
                }
            }
        }
        // The speed limit that binds: the nav cap or the sensing rule when
        // it is below the goal's own limit.
        let (v_cap, own_cap, speed_by) = self.goal_v_cap(max_speed, now_ms);
        let shape = Shape {
            pos: pos_ne,
            dt,
            gl: self.goal_limits_now(now_ms),
            v_cap,
            speed_by,
            capped: self.speed_capped(now_ms),
            home,
            max_dist,
            subject: subject_kept,
            traj: None,
        };
        let target = if close { None } else { self.plan.target };
        let Some(target) = target else {
            let vantage = goal.as_ref().is_some_and(|g| g.kind == GoalKind::Vantage);
            self.hold_reason = if close {
                Some(HOLD_OBSTACLE_CLOSE)
            } else if self.awaits_plan(now_ms) {
                // Nothing is in the way: the plan is being made.
                None
            } else if vantage {
                Some(HOLD_NO_VANTAGE)
            } else {
                Some("blocked")
            }
            .map(Into::into);
            let ask = self.held_ask(goal.as_ref(), max_speed, pos_ne, dt, now_ms);
            if close {
                self.hard_stop_hold(pos, yaw, ask, &shape, now_ms);
                return;
            }
            // Blocked or no vantage: slow to a stop on the goal profile and
            // hold where it ends. The brake's push walks the hold back out
            // of the margin.
            let hold_d = self.plan_hold.map_or(pos[2], |h| h[2]);
            let hold_d = match floor_d {
                Some(f) if f < hold_d => clamp_d(f, 0.0, pos[2], agl, FLOOR_AGL_M, vertical.ceil).0,
                _ => hold_d,
            };
            let mut r = self.goal_ref(pos, yaw, now_ms);
            let mut limits = 0;
            let v = self.fly_shaped(&mut r, [0.0, 0.0], &shape, &mut limits, now_ms);
            // A forward view only: the hold looks along the way the trajectory
            // planner found outside it (glancing from a subject), to see it.
            let face = subject.map(|s| geo::bearing_of(geo::sub(s, pos_ne)));
            let look = self.retreat_look(now_ms).or(self.traj_look(face, now_ms));
            let yaw_cmd = r.slew_yaw(look, &self.look_limits(&shape.gl, now_ms), dt);
            r.at_ms = now_ms;
            self.motion_ref = Some(r);
            let hold = [r.p[0], r.p[1], hold_d];
            self.plan_hold = Some(hold);
            self.setpoint = Some(hold);
            let cmd = geo::add(v, geo::scale(geo::sub(r.p, pos_ne), FC_POS_GAIN));
            self.command = Some(Tick::hold(
                now_ms,
                ask,
                cmd,
                [v[0], v[1], 0.0],
                r.sh.a,
                limits,
            ));
            self.send(
                Motion::Track {
                    p: hold,
                    v: [v[0], v[1], 0.0],
                    a: [r.sh.a[0], r.sh.a[1], 0.0],
                    yaw: yaw_cmd,
                },
                now_ms,
            );
            return;
        };
        self.hold_reason = None;
        self.plan_hold = None;
        let detour = self.plan.state == AvoidState::Detour;
        // The trajectory planner flies: its reference, the carrot ahead on
        // it as the target ([`traj`]).
        let traj = self.traj_ref(now_ms).filter(|_| !climbing);
        // A straight plan to a skill's goal: fly the goal as it is now, not
        // as it was at the last replan. Replanned every PLAN_PERIOD_MS, a
        // moving goal would step every 200 ms. A vantage goal's target is
        // the vantage point the planner chose, not the goal's own point.
        let target = match (&goal, self.plan.goal) {
            _ if traj.is_some() => traj.map_or(target, |t| t.carrot),
            (Some(g), Some(planned))
                if !detour && target == planned && g.kind != GoalKind::Vantage =>
            {
                live_goal(g, self.skill_goal_age_ms(now_ms))
            }
            _ => target,
        };
        let mut r = self.goal_ref(pos, yaw, now_ms);
        // Climbing first, a goto stands where it is.
        let asked = match &traj {
            _ if climbing => [0.0, 0.0],
            Some(t) => t.v,
            None => self.goal_ask(goal.as_ref(), pos_ne, geo::sub(target, r.p), &shape.gl, dt),
        };
        // Every limit that changes what was asked, for the published command:
        // the speed limit that binds when the ask is over it, and the goal's
        // own limit when its own velocity is.
        let mut limits = if geo::norm(asked) > v_cap + 1e-3 {
            speed_by
        } else {
            0
        };
        let own = goal.as_ref().map_or([0.0; 2], |g| [g.vn, g.ve]);
        if geo::norm(own) > own_cap + 1e-3 {
            limits |= limit::SPEED;
        }
        let want = geo::clamp_len(asked, v_cap);
        let shape = Shape { traj, ..shape };
        let v = self.fly_shaped(&mut r, want, &shape, &mut limits, now_ms);
        // Forward-only: see a held back-away's way, else face a guarded person, else glance.
        let face = subject.map(|s| geo::bearing_of(geo::sub(s, pos_ne)));
        let traj_look = face.and(self.traj_look(face, now_ms));
        let unseen = self.unseen_look(face, now_ms).or(traj_look);
        let look = self.guard_look(pos_ne, now_ms).or(unseen);
        let want_yaw = (look.or(goal_yaw)).or_else(|| match subject {
            Some(s) => Some(geo::bearing_of(geo::sub(s, pos_ne))),
            None if geo::dist(target, pos_ne) > 1.0 => {
                Some(geo::bearing_of(geo::sub(target, pos_ne)))
            }
            // At the target with a forward view only: look along the way the
            // trajectory planner found outside it (a goto's route at rest).
            None => self.plans.flown.look(now_ms),
        });
        let want_yaw = want_yaw.filter(|y| y.is_finite());
        let yaw_cmd = r.slew_yaw(want_yaw, &self.look_limits(&shape.gl, now_ms), dt);
        r.at_ms = now_ms;
        self.motion_ref = Some(r);
        // Climbing clear of the subject: the setpoint is raised to the climb
        // floor, never lowered to it, and a descending feed-forward dropped.
        let (goal_d, vd) = match (floor_d, goal.as_ref().map_or(0.0, |g| g.vd)) {
            (Some(f), vd) if f < goal_d => (f, vd.min(0.0)),
            (_, vd) => (goal_d, vd),
        };
        let (goal_d, vd) = self.goal_height(goal_d, vd, pos[2], &vertical, now_ms);
        let sp = [r.p[0], r.p[1], goal_d];
        self.setpoint = Some(sp);
        // The FC's pull toward the reference is held so the commanded speed
        // stays within the goal's limit.
        let cmd = geo::clamp_len(
            geo::add(v, geo::scale(geo::sub(r.p, pos_ne), FC_POS_GAIN)),
            v_cap.max(geo::norm(v)),
        );
        self.command = Some(Tick {
            at_ms: now_ms,
            ask: Ask {
                target_ne: Some(target),
                vel: asked,
                v_cap,
            },
            cmd,
            sp_vel: [v[0], v[1], vd],
            sp_acc: r.sh.a,
            limits,
            bound_by: limits & speed_by,
        });
        self.send(
            Motion::Track {
                p: sp,
                v: [v[0], v[1], vd],
                a: [r.sh.a[0], r.sh.a[1], 0.0],
                yaw: yaw_cmd,
            },
            now_ms,
        );
    }
}
