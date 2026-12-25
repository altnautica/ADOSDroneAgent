//! The trajectory planner in the control loop ([`crate::planner::TrajPlanner`]).
//!
//! Under `pilot.planner = trajectory` it plans every skill goal (but a
//! vantage goal) and goto at [`crate::planner::TRAJ_PERIOD_MS`] within the
//! profile's goal limits, and the goal flies the committed trajectory: the
//! trajectory is the shaped motion, so the reference takes its position,
//! velocity and acceleration as they are while nothing slows it. Every
//! brake and cap still applies after it: one that slows the ask hands the
//! reference back to the shaper from where it is, and the next plan starts
//! from there, so the brake can only slow what the trajectory asks. Under
//! `reactive` it plans at the grid planner's period beside it and is
//! published as the `trajectory` shadow; a goto the grid planner finds
//! blocked then follows its route.

use ados_planning::{Limits, PlanError};
use ados_protocol::pilot::{AvoidState, Goal, Owner, SensingTier};

use crate::config::PlannerMode;
use crate::core::control::sensing::glance;
use crate::core::{Pilot, ShadowCmd};
use crate::geo::{self, V2};
use crate::model::{limits, HOLD_CAPTURE_MPS};
use crate::planner::{still_clear, Flown, Outcome, Plan, Planned, TrajGoal, TrajRef};

/// The reference keeps to the committed trajectory within this, m …
const TRACK_TOL_M: f32 = 0.5;
/// … and m/s.
const TRACK_TOL_MPS: f32 = 0.5;
/// The shadow's source name.
pub const SHADOW_SOURCE: &str = "trajectory";
/// The most the nose turns from a subject to look along the way the
/// trajectory planner could not see, degrees. An orbit's or a side
/// follow's way, square to the subject, bends in toward it, so a 30°
/// glance brings the plan's sure part within the 50° it is kept to, while
/// the subject stays inside an 87° camera's view through the yaw's lag
/// behind it. On a depth-tier orbit (8 seeds) 30° went all the way round
/// on every seed with the subject in view 0.91-0.97 of the time; 40° kept
/// it in view 0.80-0.85, 60° (the seen-space hold's glance) 0.55-0.60,
/// and 20-25° stalled the orbit on some seeds.
const TRAJ_GLANCE_DEG: f32 = 30.0;
/// Slower than this the committed trajectory names no way to glance
/// along, m/s.
const MOTION_LOOK_MPS: f32 = 0.5;

fn reason(out: Outcome) -> Option<&'static str> {
    match out {
        Outcome::Committed => None,
        Outcome::Kept(PlanError::NoPath) => Some("no-path"),
        Outcome::Kept(PlanError::NoBackup) => Some("no-backup"),
        Outcome::Kept(PlanError::Timeout) => Some("search-budget"),
        Outcome::Blocked => Some("blocked"),
    }
}

impl Pilot {
    /// The trajectory planner flies the goals.
    pub(in crate::core) fn traj_flies(&self) -> bool {
        self.settings.pilot.planner == PlannerMode::Trajectory
    }

    /// What the trajectory planner's last replan did (flown or in shadow);
    /// `None` while it plans no goal.
    pub fn trajectory_outcome(&self) -> Option<Outcome> {
        self.plans.flown.last
    }

    /// What the trajectory planner is asked for `goal`: a plan from where the
    /// committed
    /// trajectory is now, while the reference the goal flies keeps to it
    /// (within [`TRACK_TOL_M`] and [`TRACK_TOL_MPS`]); else from that
    /// reference (the vehicle's own state when none flew just before): a
    /// reference a brake slowed, or one the grid planner flew in shadow
    /// mode, is planned from as it is. On a forward view, out of a hover
    /// (nothing committed, the reference slower than [`HOLD_CAPTURE_MPS`])
    /// the plan starts at rest: a plan that first undoes a hover's drift
    /// backward loops out of the view and is refused, replan after replan.
    /// The plan starts `lead_ms` from now, when its answer is due, from where
    /// the trajectory (or the reference, going on as it moves) will be then.
    /// `None` without a heading.
    pub(in crate::core) fn traj_goal(
        &self,
        goal: &Goal,
        pos: [f32; 3],
        now_ms: u64,
        lead_ms: u64,
    ) -> Option<TrajGoal> {
        let yaw = self.yaw(now_ms)?;
        let (at_ms, lead_s) = (now_ms + lead_ms, lead_ms as f32 / 1000.0);
        let on = |p: V2, v: V2| geo::add(p, geo::scale(v, lead_s));
        let r = self.goal_ref(pos, yaw, now_ms);
        let flown = &self.plans.flown;
        let start = match flown.sample(now_ms) {
            Some(t)
                if geo::dist(t.p, r.p) < TRACK_TOL_M && geo::dist(t.v, r.sh.v) < TRACK_TOL_MPS =>
            {
                let t = flown.sample(at_ms).unwrap_or(t);
                [t.p, t.v, t.a]
            }
            None if self.forward_view(now_ms) && geo::norm(r.sh.v) < HOLD_CAPTURE_MPS => {
                [r.p, [0.0; 2], [0.0; 2]]
            }
            _ => [on(r.p, r.sh.v), r.sh.v, r.sh.a],
        };
        let at = [pos[0], pos[1]];
        let vel = self
            .fc
            .fresh_local(now_ms)
            .map_or([0.0; 2], |l| [l.vn, l.ve]);
        let max_speed = match self.owner() {
            Owner::Goto => limits(self.settings.pilot.profile).v_h,
            _ => goal.max_speed_mps,
        };
        // The speed limit (goal, nav cap, sensing rule) bounds the plan; its
        // acceleration and jerk are the profile's stick limits (the ones
        // the sensing rule brakes on), held to any nav cap's acceleration,
        // not the goal shaper's comfort limits: the trajectory is flown as
        // it is, already smooth.
        let (v_cap, _, _) = self.goal_v_cap(max_speed, now_ms);
        let pl = self.profile_limits();
        let a_max = pl.a_acc.min(pl.a_brk).min(self.limits_now(now_ms).a_h);
        let margin = self.margin();
        // The depth and camera tiers see ahead only: a plan keeps inside
        // their view.
        let forward = self.forward_view(now_ms);
        Some(TrajGoal {
            pos: at,
            down: pos[2],
            body: on(at, vel),
            start,
            goal: [goal.n, goal.e],
            goal_vel: [goal.vn, goal.ve],
            margin,
            heading: forward.then_some(yaw),
            subject: self.route_keepout(goal, pos, margin),
            fence: Some(self.plan_fence(at)),
            limits: Limits {
                v_max: v_cap,
                a_max,
                j_max: pl.jerk,
            },
            now_ms: at_ms,
        })
    }

    /// Judge a trajectory that took time to make by now: the vehicle flies
    /// it only if it is still where the reference is
    /// ([`TRACK_TOL_M`], [`TRACK_TOL_MPS`]) and keeps out of what is seen
    /// now. Else the committed one flies on, while that keeps out itself.
    pub(in crate::core) fn join_traj(&mut self, p: &mut Planned, now_ms: u64) {
        let g = self
            .planned_goal(now_ms)
            .zip(self.pos(now_ms))
            .and_then(|(goal, pos)| self.traj_goal(&goal, pos, now_ms, 0));
        let Some(g) = g else {
            p.flown.committed.clear();
            p.plan = Plan::hold(AvoidState::Blocked);
            return;
        };
        let scene = self.scene(now_ms);
        let clear = |f: &Flown| {
            f.committed
                .plan()
                .is_none_or(|plan| still_clear(&scene, &g, plan))
        };
        let joins = p.flown.sample(now_ms).is_some_and(|t| {
            geo::dist(t.p, g.start[0]) < TRACK_TOL_M && geo::dist(t.v, g.start[1]) < TRACK_TOL_MPS
        });
        if p.flown.last == Some(Outcome::Committed) && !(joins && clear(&p.flown)) {
            p.flown.keep(&self.plans.flown);
            self.plans.due = true;
        }
        if !clear(&p.flown) {
            p.flown.committed.clear();
        }
        p.plan = p.flown.view(&self.obstacles.grid, g.pos, now_ms);
    }

    /// Publish what the trajectory planner did beside the grid planner as
    /// the shadow.
    pub(in crate::core) fn shadow_traj(&mut self, out: Outcome, now_ms: u64) {
        let flown = &self.plans.flown;
        let cmd = flown.sample(now_ms).map(|r| ShadowCmd {
            at_ms: now_ms,
            pos_ne: r.p,
            vel_ne: r.v,
            acc_ne: r.a,
            path_ne: flown.committed.path(now_ms, 16),
            committed: r.on_backup,
            reason: reason(out),
        });
        self.set_shadow(SHADOW_SOURCE, cmd);
    }

    /// The committed trajectory's reference this tick while it flies the
    /// goal; `None` when the grid planner flies or nothing is committed.
    pub(super) fn traj_ref(&self, now_ms: u64) -> Option<TrajRef> {
        if !self.traj_flies() || self.plan.target.is_none() {
            return None;
        }
        self.plans.flown.sample(now_ms)
    }

    /// The live map's tier sees ahead only (`depth`, `camera`).
    fn forward_view(&self, now_ms: u64) -> bool {
        self.world.live_3d(now_ms)
            && matches!(self.world.tier(), SensingTier::Depth | SensingTier::Camera)
    }

    /// The heading to look along while the trajectory planner's last plans
    /// lay outside a forward view ([`crate::planner::Flown::look`]): along
    /// them, or with a subject to face at bearing `face`, a glance from it
    /// toward them, so the camera sees the way sideways of the subject and
    /// the next plan is kept (an orbit no longer stalls facing the
    /// subject); the glance only while the planner flies (in shadow its
    /// plans are flown by nothing). Flying a subject's goal on a forward
    /// view, also a glance along the committed trajectory's motion: a
    /// vehicle facing its subject while it flies sideways round something
    /// sees where it goes, and a person walking into that way from beside
    /// the camera's view is seen and kept clear of. A goal that sets its own
    /// yaw (a search sweep's vantage goal) keeps it: no motion glance.
    pub(super) fn traj_look(&self, face: Option<f32>, now_ms: u64) -> Option<f32> {
        if let Some(b) = self.plans.flown.look(now_ms) {
            return (face.is_none() || self.traj_flies()).then(|| glance(face, b, TRAJ_GLANCE_DEG));
        }
        let own_yaw = self.skill_goal().is_some_and(|g| g.yaw.is_some());
        let f = face.filter(|_| !own_yaw)?;
        let t = self
            .traj_ref(now_ms)
            .filter(|_| self.forward_view(now_ms))?;
        (geo::norm(t.v) >= MOTION_LOOK_MPS)
            .then(|| glance(Some(f), geo::bearing_of(t.v), TRAJ_GLANCE_DEG))
    }
}
