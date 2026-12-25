//! The 50 Hz control loop: failsafes, owner transitions driven by sticks, and
//! the setpoint for whoever owns motion.

use ados_protocol::pilot::{AvoidState, ControlMode, Owner, Sticks, VehicleClass};

use super::position_check::HOLD_POSITION_UNVERIFIED;
use super::{Out, Pilot, SwarmGoal, PLAN_PERIOD_MS, STICKS_PERIOD_MS};
use crate::fc::heartbeat;
use crate::flows::banner;
use crate::geo::{self, V2};
use crate::planner;

mod aircraft_guard;
mod blind;
mod brake;
mod brake_slew;
mod energy;
mod failsafes;
mod hold_flight;
mod limiter;
mod motion_ref;
mod mover_guard;
mod obstacle_data;
mod ordered_return;
mod plan;
mod planning;
mod replan;
mod retreat;
mod route;
mod route_home;
mod sensing;
mod stall;
mod sticks;
mod subject_guard;
pub(super) mod supervisor;
mod trail;
mod vantage_goal;
pub(super) use aircraft_guard::beside as aircraft_beside;
pub use brake::*;
pub(super) use failsafes::Failsafes;
use limiter::{finite, NeAsk};
pub(super) use limiter::{Motion, VerticalGuard};
pub(super) use motion_ref::MotionRef;
pub(super) use mover_guard::MoverGuards;
pub(super) use plan::{FollowView, GotoHeight};
pub(super) use planning::Plans;
pub(super) use retreat::ViewLog;
use retreat::TURN_LEAD_S;
#[cfg(test)]
pub use route::{check_legs, legs_of, Origin};
pub use route::{route_of, Route, RouteItem, CONFINED_CAP_MPS};
#[cfg(test)]
pub(super) use route_home::Routed;
pub(super) use sensing::UnseenStall;
pub(super) use subject_guard::SubjectTrack;
pub use supervisor::{Resume, Supervisor};
pub use vantage_goal::HOLD_NO_VANTAGE;

/// Takeover: any axis above this for `TAKEOVER_MS`.
const TAKEOVER_AXIS: f32 = 0.9;
const TAKEOVER_MS: u64 = 1000;
/// Mission pre-emption: deflection above this for `PREEMPT_MS`.
const PREEMPT_AXIS: f32 = 0.3;
const PREEMPT_MS: u64 = 300;
/// Landing: switch to LAND below this height.
pub(super) const LAND_SWITCH_AGL_M: f32 = 0.6;
/// Floor for stick descent.
const FLOOR_AGL_M: f32 = 0.5;
/// Swarm goals older than this are dropped.
const SWARM_STALE_MS: u64 = 500;
/// Goto arrival radius.
const GOTO_ARRIVE_M: f32 = 1.0;

/// The FC's response time the stick brake plans for. In the SITL x500 traces
/// the measured velocity trails a cut setpoint by about 0.5 s at cruise and
/// keeps rising for 0.6 s when the cut comes mid-acceleration (the FC first
/// unwinds its acceleration at its jerk limit), so 0.8 s.
pub const BRAKE_LAG_S: f32 = 0.8;
/// Obstacles further than this never limit stick flight.
const BRAKE_RANGE_M: f32 = 20.0;
/// Hard stop: an obstacle closer than this fraction of the margin forces a
/// hold (only motion away from it is left).
pub const HARD_STOP_FRAC: f32 = 0.6;
/// `hold_reason` while the hard stop holds.
pub const HOLD_OBSTACLE_CLOSE: &str = "obstacle-close";
/// `hold_reason` while avoid is on and the obstacle data is stale.
pub const HOLD_OBSTACLE_STALE: &str = "obstacle-data-stale";
/// A braked velocity under this counts as stopped (`avoid_state` blocked).
const STOPPED_MPS: f32 = 0.1;
/// Bearing sectors (5°) the stick brake keeps one constraint per.
const BRAKE_SECTORS: usize = 72;
/// The FC's horizontal position-loop gain (ArduPilot `PSC_POSXY_P` default):
/// with a position setpoint it asks for the feed-forward plus this times
/// the distance to the target.
const FC_POS_GAIN: f32 = 1.0;
/// `hold_reason` while the attitude is stale.
pub const HOLD_ATTITUDE_STALE: &str = "attitude-stale";
/// The hold reasons that last only as long as what they name.
const PASSING: [&str; 8] = [
    obstacle_data::HOLD_NO_OBSTACLE_DATA,
    HOLD_OBSTACLE_CLOSE,
    HOLD_OBSTACLE_STALE,
    HOLD_POSITION_UNVERIFIED,
    HOLD_ATTITUDE_STALE,
    limiter::HOLD_HEIGHT_UNKNOWN,
    limiter::HOLD_PERSON_NEAR,
    limiter::HOLD_AIRCRAFT_NEAR,
];

fn max_abs(a: [f32; 4]) -> f32 {
    a.iter().fold(0.0f32, |m, v| m.max(v.abs()))
}

impl Pilot {
    /// One control tick at `now_ms`.
    pub fn tick(&mut self, now_ms: u64) {
        self.control_tick(now_ms);
        self.latch_tick();
    }

    fn control_tick(&mut self, now_ms: u64) {
        let dt = self.last_tick_ms.map_or(0.02, |t| {
            (now_ms.saturating_sub(t) as f32 / 1000.0).clamp(0.001, 0.1)
        });
        self.last_tick_ms = Some(now_ms);
        // Set again below only while this tick flies a goal or the sticks.
        self.command = None;
        self.stick = None;
        self.fleet_tick(now_ms);
        if self.fs.timers.heartbeat_due(now_ms) {
            self.mav(heartbeat());
        }
        if self.banner.as_ref().is_some_and(|b| b.until_ms <= now_ms) {
            self.banner = None;
        }
        self.check_take(now_ms, false);
        self.check_arming(now_ms);
        self.check_land_start(now_ms);
        if !self.fc.linked(now_ms) {
            return;
        }
        if let Some(r) = self.auth.expire(now_ms) {
            self.out.push(Out::Revoked(r));
            self.brake_hold(Some("lease-revoked"));
        }
        self.airframe.tick(&self.fc, now_ms);
        self.drive_launch(now_ms);
        self.track_touchdown(now_ms);
        if let (Some(p), Some(g)) = (self.pos_ne(now_ms), self.fc.ground.as_mut()) {
            g.flown(p);
        }
        let axes = self.stick_axes();
        if self.owner() == Owner::Tuning {
            self.tuning_axes = axes;
            // With no RC transmitter nothing else catches a lost operator
            // during a tuning flight.
            if !self.settings.pilot.rc_receiver.is_present() {
                self.failsafes(now_ms);
            }
            return;
        }
        if self.fc.unflown().is_some() {
            return;
        }
        let raw = self.raw_axes();
        self.stick_transitions(axes, raw, now_ms);
        self.failsafes(now_ms);
        self.enforce_position_check(now_ms);
        self.low_battery(now_ms);
        self.take_plans(now_ms);
        // Fresh scans after a stale spell (or the first scans of a lidar not
        // seen before) replan at once: a goal waits for no planning period.
        let recovered = matches!(self.plan.state, AvoidState::Stale | AvoidState::Unavailable)
            && self.obstacle_data_state(now_ms).is_none();
        // The trajectory planner replans at its own, faster period.
        let period = if self.traj_flies() {
            planner::TRAJ_PERIOD_MS
        } else {
            PLAN_PERIOD_MS
        };
        // A follow intent's viewpoint, at its own period.
        self.view_tick(now_ms);
        if recovered || now_ms.saturating_sub(self.plan_ms) >= period {
            self.plan_ms = now_ms;
            if let Some(p) = self.pos_ne(now_ms) {
                self.mover_flight(now_ms);
                self.obstacles.rebuild(p, now_ms);
            }
            self.plans.due = true;
        }
        // Also between periods: a plan was still under way when one was due.
        if self.plans.due {
            self.replan(now_ms);
        }
        self.confined_tick(now_ms);
        self.sensing_tick(now_ms);
        self.supervise(now_ms);
        self.route_home(now_ms);
        self.fly(axes, dt, now_ms);
    }

    /// Operator axes as the pilot may use them: gated, and only in `ados` mode.
    fn stick_axes(&self) -> [f32; 4] {
        if self.control_mode() == ControlMode::Ados {
            self.sessions.effective_axes()
        } else {
            [0.0; 4]
        }
    }

    /// Operator axes before the handover gate (for detecting a takeover).
    fn raw_axes(&self) -> [f32; 4] {
        if self.control_mode() == ControlMode::Ados && self.sessions.owner.is_some() {
            self.sessions.axes
        } else {
            [0.0; 4]
        }
    }

    /// `axes` are the gated sticks (what may fly, and what a skill's nudges
    /// see); `raw` the operator's actual deflection, which decides takeovers.
    /// Every stick takeover re-arms the gate, so the vehicle holds until the
    /// sticks are centred.
    fn stick_transitions(&mut self, axes: [f32; 4], raw: [f32; 4], now_ms: u64) {
        if self.fc.vehicle_class() == VehicleClass::Vtol {
            // ArduPlane drops local position targets: sticks never fly one.
            return;
        }
        let deflect = max_abs(raw);
        match self.owner() {
            Owner::Skill => {
                if now_ms.saturating_sub(self.sticks_ms) >= STICKS_PERIOD_MS {
                    self.sticks_ms = now_ms;
                    if let Some(l) = self.auth.lease() {
                        self.out.push(Out::Sticks(Sticks {
                            lease_id: l.id,
                            axes,
                        }));
                    }
                }
                if self
                    .takeover
                    .update(deflect > TAKEOVER_AXIS, now_ms, TAKEOVER_MS)
                {
                    self.note_operator_took(now_ms);
                    self.launcher.clear();
                    self.revoke("takeover");
                    self.brake_hold(None);
                    self.sessions.arm_gate();
                    self.banner = Some(banner("pilot.banner.pilot_took_control", &[], now_ms));
                }
            }
            Owner::MissionFc => {
                if self
                    .mission_preempt
                    .update(deflect > PREEMPT_AXIS, now_ms, PREEMPT_MS)
                {
                    self.note_operator_took(now_ms);
                    self.launcher.clear();
                    let g = self.family().guided();
                    self.set_mode(g, now_ms);
                    self.set_owner(Owner::Pilot, "stick");
                    self.engage_pilot(now_ms);
                    self.sessions.arm_gate();
                    self.mission_paused = true;
                    self.banner = Some(banner("pilot.banner.pilot_took_control", &[], now_ms));
                }
            }
            Owner::Idle | Owner::FcMode
                if self.fc.armed && self.in_guided() && deflect > PREEMPT_AXIS =>
            {
                self.note_operator_took(now_ms);
                self.launcher.clear();
                self.set_owner(Owner::Pilot, "stick");
                self.engage_pilot(now_ms);
                self.sessions.arm_gate();
            }
            Owner::Swarm | Owner::Goto if deflect > PREEMPT_AXIS => {
                self.note_operator_took(now_ms);
                self.launcher.clear();
                self.set_owner(Owner::Pilot, "stick");
                self.goto = None;
                self.swarm = None;
                self.engage_pilot(now_ms);
                self.sessions.arm_gate();
            }
            _ => {
                self.takeover.update(false, now_ms, TAKEOVER_MS);
                self.mission_preempt.update(false, now_ms, PREEMPT_MS);
            }
        }
    }

    /// Produce this tick's command for the owner.
    fn fly(&mut self, axes: [f32; 4], dt: f32, now_ms: u64) {
        self.setpoint = None;
        self.brake_avoid = AvoidState::Clear;
        // A goal's stale hold lasts only while every tick keeps it.
        let stale_hold = self.stale_hold.take();
        if !self.fc.armed || !self.in_guided() {
            return;
        }
        if self.owner() != Owner::Skill && self.owner() != Owner::Goto {
            self.vertical.no_goal();
        }
        if !self.landing {
            self.vertical.no_landing();
        }
        let Some(pos) = self.pos(now_ms) else {
            if self.landing {
                self.land_in_place(now_ms);
            }
            return;
        };
        let forward_flight =
            self.fc.vehicle_class() == VehicleClass::Fixedwing || self.fc.vtol_forward();
        if forward_flight {
            if self.owner() == Owner::Pilot {
                self.fly_wing(axes, dt, now_ms);
            }
            return;
        }
        if !matches!(
            self.owner(),
            Owner::Pilot | Owner::Skill | Owner::Goto | Owner::Swarm
        ) {
            return;
        }
        let Some(yaw) = self.yaw(now_ms) else {
            // Which way the sticks, the scans and a held heading point is
            // unknown: no motion until the attitude is heard again.
            if self.landing {
                self.land_in_place(now_ms);
                return;
            }
            self.passing_hold(Some(HOLD_ATTITUDE_STALE));
            self.cap_flown([0.0; 2], now_ms);
            self.send_stop(now_ms);
            return;
        };
        self.mover_guards(now_ms);
        match self.owner() {
            // The climb a return begins with: no sticks fly it.
            Owner::Pilot if self.sup.climb.is_some() => self.fly_climb(dt, now_ms),
            // The operator's sticks fly the stick limits; the pilot's own
            // holds and landing, with no stick session, the profile's.
            Owner::Pilot if self.sessions.owner.is_some() => {
                self.fly_sticks(axes, pos, yaw, dt, now_ms)
            }
            Owner::Pilot => self.fly_hold(axes, pos, yaw, dt, now_ms),
            Owner::Skill | Owner::Goto => self.fly_plan(pos, yaw, dt, stale_hold, now_ms),
            // Unknown obstacles: the swarm goal is not flown; the pilot holds.
            _ if self.obstacle_data_stale(now_ms) => {
                self.brake_hold(Some(HOLD_OBSTACLE_STALE));
            }
            _ => match self.swarm {
                Some(g) if now_ms.saturating_sub(g.at_ms) <= SWARM_STALE_MS => {
                    self.fly_swarm(g, dt, now_ms);
                }
                _ => self.brake_hold(None),
            },
        }
    }

    /// The operator's sticks on a plane, or a VTOL in forward flight.
    fn fly_wing(&mut self, axes: [f32; 4], dt: f32, now_ms: u64) {
        let lim = crate::fixedwing::PlaneLimits::from_params(|n| self.fc.params.get(n).copied());
        let tx = self.tx();
        let msgs = self.fw.step(
            axes,
            self.settings.pilot.profile,
            &lim,
            self.settings.pilot.min_agl_fw_m,
            dt,
            now_ms,
            &tx,
        );
        for m in msgs {
            self.mav(m);
        }
    }

    /// A swarm goal's velocity, inside every limit any owner flies in.
    fn fly_swarm(&mut self, g: SwarmGoal, dt: f32, now_ms: u64) {
        let lim = self.limits_now(now_ms);
        // The ramp first, then the limiter: its cut flies at once.
        let asked = geo::clamp_len(finite([g.vel[0], g.vel[1]]), lim.v_h);
        let ask = NeAsk {
            v: self.cap_ramp(asked, now_ms),
            v_cap: lim.v_h,
            subject: None,
            a_up: lim.a_h,
            dt,
        };
        let out = self.limit_ne(&ask, now_ms);
        self.cap_flown(out.v, now_ms);
        if out.cut {
            self.note_avoid(asked, out.v);
        }
        let b = self.vertical_bounds(lim.v_up, lim.v_down, None, true, now_ms);
        let vd = if g.vel[2].is_finite() { g.vel[2] } else { 0.0 };
        self.passing_hold(b.held.filter(|_| vd > 0.0));
        let v = [out.v[0], out.v[1], vd.clamp(-b.up, b.down)];
        let yaw_rate = self
            .pos_ne(now_ms)
            .zip(self.yaw(now_ms))
            .and_then(|(p, yaw)| Some(geo::wrap_pi(self.guard_turn(p, yaw, now_ms)? - yaw)))
            .map_or(0.0, |turn| turn / TURN_LEAD_S);
        self.send(Motion::Velocity { v, yaw_rate }, now_ms);
    }

    /// `hold_reason` for a condition that holds the vehicle while it lasts
    /// ([`PASSING`]). Cleared, it goes back to what a supervisor hold is
    /// about (a stall waiting for the operator still holds), else to none.
    fn passing_hold(&mut self, reason: Option<&'static str>) {
        if let Some(r) = reason {
            self.hold_reason = Some(r.into());
            return;
        }
        let passing = |r: &str| PASSING.contains(&r);
        if self.hold_reason.as_deref().is_some_and(passing) {
            self.hold_reason = self
                .sup
                .hold
                .as_ref()
                .filter(|_| self.supervised().is_some())
                .map(|h| h.reason)
                .filter(|r| !passing(r))
                .map(Into::into);
        }
    }
}

/// How fast `v` still goes the way `ask` asked, m/s (the speed of `v` when
/// nothing was asked): a brake that leaves only a push sideways or back out
/// of the margin has stopped the asked motion.
fn progress(ask: V2, v: V2) -> f32 {
    let n = geo::norm(ask);
    if n < 1e-3 {
        geo::norm(v)
    } else {
        geo::dot(v, ask) / n
    }
}
