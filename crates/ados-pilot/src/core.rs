//! The pilot state machine: FC frames, client requests and a 50 Hz tick in;
//! MAVLink frames, lease events and published state out. Pure and
//! deterministic (time is passed in), so every C2/C10 rule is unit-tested
//! without sockets.

mod action_log;
mod actions;
mod arming;
mod control;
mod events;
mod fleet;
mod nav_cap;
mod no_rc;
mod operator;
mod overhead_ahead;
mod pos_reset;
mod position_check;
mod requests;
mod scan_attitude;
mod setup_lift;
mod state;
mod subject_feed;
mod take;
mod touchdown;
mod trace;
mod world_feed;
pub(crate) use actions::sets_option;
pub use fleet::SwarmGoal;
pub(crate) use trace::limit;
pub use trace::{ShadowCmd, SHADOW_MAX_AGE_MS};

use std::collections::HashMap;

use ados_protocol::mavlink::ardupilotmega::MavMessage;
use ados_protocol::pilot::{
    ActionResult, Banner, GoalStatus, LeaseReply, LeaseRevoked, Mission, Owner, Sticks, ViewDemand,
};

use crate::authority::Authority;
use crate::config::{HeightRef, Settings};
use crate::fc::{FcState, Tx};
use crate::fixedwing::Fixedwing;
use crate::flows::{HoldDetector, Sessions};
use crate::geo::V2;
use crate::modes::Family;
use crate::obstacles::{Obstacles, Scratch};
use crate::planner::Plan;

/// Control loop period.
pub const TICK_MS: u64 = 20;
/// Planner and grid rebuild period (5 Hz).
pub const PLAN_PERIOD_MS: u64 = 200;
/// `sticks` messages to the lease holder (20 Hz).
pub const STICKS_PERIOD_MS: u64 = 50;
/// A mode change within this long of our own DO_SET_MODE is ours.
pub const OWN_MODE_WINDOW_MS: u64 = 3000;
/// A mode change within this long of a ground station's mode command for it
/// (seen by the router) is the operator's, not a failsafe.
pub const CLIENT_MODE_WINDOW_MS: u64 = 2000;

/// Something the runtime must deliver.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A frame for the flight controller.
    Mav(Box<MavMessage>),
    /// `lease.revoked`, to every subscriber (the plugin host routes it).
    Revoked(LeaseRevoked),
    /// `sticks`, to every subscriber while a skill owns motion.
    Sticks(Sticks),
    /// `goal.status`, at every replan while the lease goal is a vantage
    /// goal (the plugin host forwards it to the holder only).
    GoalStatus(GoalStatus),
    /// Persist `section.key = value` in the agent config.
    Persist {
        section: &'static str,
        key: &'static str,
        value: String,
    },
    /// The answer to a deferred action ([`Reply::Deferred`]).
    Answer(u64, ActionResult),
}

/// The reply to one request on the requester's connection.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    None,
    Lease(LeaseReply),
    Action(ActionResult),
    /// Answered later by [`Out::Answer`] with this token.
    Deferred(u64),
}

pub struct Pilot {
    pub settings: Settings,
    pub fc: FcState,
    pub auth: Authority,
    pub obstacles: Obstacles,
    /// The newest voxel map from Navigation ([`world_feed`]).
    pub world: crate::world::VoxWorld,
    /// This tick's sensing tier, seen-clear range and speed limit
    /// ([`control`]'s `sensing`); `None` without an obstacle sensor.
    sensing: Option<ados_protocol::pilot::Sensing>,
    /// The heading a forward-looking tier's goal turns to while the
    /// seen-space hold stops its motion, and until when (ms)
    /// ([`control`]'s `sensing`).
    unseen_look: Option<(f32, u64)>,
    /// The seen-space hold's stall: since when it has left the goal no
    /// motion while its look lasts, and the goal ([`control`]'s `sensing`).
    unseen_stall: Option<control::UnseenStall>,
    /// The heading the nose turns to while a guard's back-away is held to
    /// the ways a forward-looking tier looked along lately, and until when
    /// (ms), and the headings the nose held lately ([`control`]'s `retreat`).
    retreat_look: Option<(f32, u64)>,
    view_log: control::ViewLog,
    /// FC attitudes by host-monotonic arrival, for levelling each scan at
    /// its capture ([`scan_attitude`]).
    att_log: scan_attitude::AttitudeLog,
    /// The host CLOCK_MONOTONIC in ns, the clock scans are stamped on; the
    /// service sets it, and unset (0) the newest attitude levels every scan.
    pub mono_ns: fn() -> u64,
    /// Returns over the swept band lately, for the report of the leaves
    /// along a skill's way ([`overhead_ahead`]).
    overhead: overhead_ahead::OverheadLog,
    /// The scanning lidar's scan arrivals and driver status.
    pub lidar: crate::sensor_health::LidarTrack,
    /// The FC IMU feeding the lidar pose (`map_status.imu_feed`).
    pub nav_imu: crate::nav_imu::NavImuTrack,
    /// The airframe's learned trim and balance for the connected FC.
    pub airframe: crate::airframe::Airframe,
    /// The hold model for the pilot's own holds and landing while no
    /// operator stick session owns the vehicle ([`crate::model::Multirotor`]).
    mr: crate::model::Multirotor,
    fw: Fixedwing,
    /// The brake's verdict this tick (stick flight, or a braked goal).
    brake_avoid: ados_protocol::pilot::AvoidState,
    plan: Plan,
    /// The route the planner holds between replans.
    held_route: crate::planner::Commit,
    /// The trajectory planner and the plan it committed: flown under
    /// `pilot.planner = trajectory`, in shadow otherwise.
    traj: crate::planner::TrajPlanner,
    plan_ms: u64,
    sessions: Sessions,
    /// The pilot's own failsafes: timers, controller-lost latch and the
    /// low-battery countdown ([`control::Failsafes`]).
    fs: control::Failsafes,
    takeover: HoldDetector,
    mission_preempt: HoldDetector,
    land_protect: HoldDetector,
    launcher: actions::Launcher,
    banner: Option<Banner>,
    hold_reason: Option<String>,
    goto: Option<[f32; 3]>,
    /// The height the goto flies at, leg by leg ([`control::GotoHeight`]).
    goto_height: Option<control::GotoHeight>,
    swarm: Option<SwarmGoal>,
    /// The swarm's other aircraft and this node's place in it ([`fleet`]).
    fleet: fleet::Fleet,
    mission: Option<Mission>,
    mission_paused: bool,
    own_mode: Option<(u32, u64)>,
    /// The last mode command a ground station sent the FC, as the router
    /// reported it.
    client_mode: Option<(events::ClientMode, u64)>,
    landing: bool,
    /// A landing reaching the ground, from the pilot's own evidence
    /// ([`touchdown`]).
    touchdown: touchdown::Touchdown,
    /// Outside `ados`: the hold position already given to the FC. Its
    /// GUIDED keeps it, so it is not streamed again, and a ground station's
    /// reposition replaces it instead of being overwritten on the next tick.
    fc_hold: Option<[f32; 3]>,
    /// The FC switched itself (or an RC switch or failsafe did) to an RTL or
    /// land mode: nothing that would put it in GUIDED or AUTO (Take control,
    /// Pause, a goto, a lease, Resume, a launch) runs until the operator
    /// changes the FC's mode.
    fc_failsafe: bool,
    /// Why the FC flies `fc_failsafe`: the `fc_mode_cause` code at the mode
    /// change. `None` while `fc_failsafe` is false.
    failsafe_cause: Option<&'static str>,
    take: take::Take,
    /// The operator's kill, arm or disarm waiting on the FC.
    arming: arming::Arming,
    /// The operator actions received lately, by id.
    recent: action_log::ActionLog,
    /// The last [`Reply::Deferred`] token given out.
    reply_token: u64,
    /// The proximity brake and no-progress rule over FC-flown missions and
    /// returns, and the return's land fallback.
    sup: control::Supervisor,
    /// The confined-place route check and cap ([`control::Route`]).
    route: control::Route,
    view: ViewDemand,
    scratch: HashMap<String, Scratch>,
    obstacles_ms: u64,
    sticks_ms: u64,
    /// When the parameters taken as absent were last asked for again.
    params_ms: u64,
    /// When each parameter was last asked for.
    param_asked_ms: HashMap<String, u64>,
    setpoint: Option<[f32; 3]>,
    /// This tick's command of a skill goal or a goto ([`trace`]); `None`
    /// on a tick that flew none.
    command: Option<trace::Tick>,
    /// The horizontal velocity last sent and when: what the limiter slews
    /// from ([`control`]'s `limiter`).
    sent_ne: Option<(V2, u64)>,
    /// The vertical guard's memory ([`control::VerticalGuard`]).
    vertical: control::VerticalGuard,
    /// This tick's stick command ([`trace`]); `None` on a tick the
    /// operator's sticks did not fly.
    stick: Option<trace::StickTick>,
    /// The goal ticks' limits and hold reasons since the last published
    /// frame.
    latch: trace::Latch,
    /// The shadow planner's latest command and its source.
    shadow: Option<(&'static str, ShadowCmd)>,
    plan_hold: Option<[f32; 3]>,
    /// The subject the skill's goals name, for the subject brake
    /// ([`control::SubjectTrack`]).
    subject_track: control::SubjectTrack,
    /// The people the separation guard keeps clear of this tick
    /// ([`control::MoverGuards`]).
    mover_guards: control::MoverGuards,
    /// A follow intent's view planner and the goal flown for it
    /// ([`control::FollowView`]).
    follow_view: control::FollowView,
    /// The pilot's one shaped reference, as the latest tick that flew it
    /// left it: the sticks or a hold flown as their owner, a skill goal or a
    /// goto ([`control::MotionRef`]).
    motion_ref: Option<control::MotionRef>,
    /// Where a skill goal or goto holds while the obstacle data is stale,
    /// from the tick it went stale; cleared on any tick that does not keep it.
    stale_hold: Option<[f32; 3]>,
    /// The EKF source set the FC flies: the last one Navigation's `plugin.navigation.state`
    /// named, the boot set before any ([`nav_cap`]).
    nav_set: u8,
    /// The last capped horizontal velocity flown and its time ([`nav_cap`]).
    cap_vel: Option<(V2, u64)>,
    /// The FC's flow against the EKF's velocity ([`position_check`]).
    flow_check: position_check::FlowCheck,
    /// Navigation's last `plugin.navigation.state` ([`position_check`]).
    extnav: Option<position_check::ExtNav>,
    /// When the operator last took the vehicle from autonomy (Pause, Land,
    /// Return, Take control, the sticks, an FC mode they commanded): autonomy
    /// started before then does not get it back. Cleared on disarm.
    operator_took_ms: Option<u64>,
    /// The operator gave the vehicle back to the swarm (`swarm_resume`) since
    /// they last took it. Cleared on disarm.
    swarm_resumed: bool,
    /// Redirected ground-station repositions are refused: the operator
    /// paused, landed or returned since, until their next other action.
    reposition_held: bool,
    last_tick_ms: Option<u64>,
    /// Setup engine verdict: `None` unknown (no item), `Some(None)` complete,
    /// `Some(Some(need))` incomplete, with the step that settles it.
    pub setup_needed: Option<Option<crate::setup::SetupNeed>>,
    /// The setup engine's active step, published while the owner is `Tuning`.
    pub setup_step: Option<&'static str>,
    /// The setup-strings key of the air wizard's last non-operator abort,
    /// published while the setup engine still shows it.
    pub setup_abort: Option<String>,
    /// The setup wizard's take-off while it is still on the ground
    /// ([`setup_lift`]).
    pub setup_lift: setup_lift::SetupLift,
    /// The FC's mission has a landing sequence.
    land_sequence: bool,
    /// When the FC was asked to start the mission's landing sequence, until
    /// it answers ([`actions`]' `land`).
    land_start_ms: Option<u64>,
    /// Unix time, ms, at ADOS time 0 (`ados_time::unix_epoch_ms`; the run's
    /// epoch on sim), added to an ADOS time for a published absolute time.
    /// 0 until the clock has a time.
    pub epoch_offset_ms: u64,
    /// The simulator's pacing speed while the pilot runs on its clock
    /// (`None` on wall time). Operator sticks are refused at any speed but
    /// 1×: a human flies in real time.
    pub sim_speed: Option<f64>,
    /// Sticks handed to the setup engine while the owner is `Tuning`.
    pub tuning_axes: [f32; 4],
    out: Vec<Out>,
}

impl Pilot {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            fc: FcState::default(),
            auth: Authority::default(),
            obstacles: Obstacles::new(),
            world: Default::default(),
            sensing: None,
            unseen_look: None,
            unseen_stall: None,
            retreat_look: None,
            view_log: Default::default(),
            att_log: Default::default(),
            mono_ns: || 0,
            overhead: Default::default(),
            lidar: Default::default(),
            nav_imu: Default::default(),
            airframe: Default::default(),
            mr: Default::default(),
            fw: Fixedwing::default(),
            plan: Plan::hold(ados_protocol::pilot::AvoidState::Clear),
            held_route: Default::default(),
            traj: crate::planner::TrajPlanner::new(),
            plan_ms: 0,
            sessions: Sessions::default(),
            fs: control::Failsafes::default(),
            takeover: HoldDetector::default(),
            brake_avoid: ados_protocol::pilot::AvoidState::Clear,
            mission_preempt: HoldDetector::default(),
            land_protect: HoldDetector::default(),
            launcher: actions::Launcher::default(),
            banner: None,
            hold_reason: None,
            goto: None,
            goto_height: None,
            swarm: None,
            fleet: Default::default(),
            mission: None,
            mission_paused: false,
            own_mode: None,
            client_mode: None,
            landing: false,
            touchdown: touchdown::Touchdown::default(),
            fc_hold: None,
            fc_failsafe: false,
            failsafe_cause: None,
            take: take::Take::default(),
            arming: arming::Arming::default(),
            recent: action_log::ActionLog::default(),
            reply_token: 0,
            sup: control::Supervisor::default(),
            route: control::Route::default(),
            view: ViewDemand::default(),
            scratch: HashMap::new(),
            obstacles_ms: 0,
            sticks_ms: 0,
            params_ms: 0,
            param_asked_ms: HashMap::new(),
            setpoint: None,
            command: None,
            sent_ne: None,
            vertical: Default::default(),
            stick: None,
            latch: trace::Latch::default(),
            shadow: None,
            plan_hold: None,
            subject_track: control::SubjectTrack::default(),
            mover_guards: Default::default(),
            follow_view: Default::default(),
            motion_ref: None,
            stale_hold: None,
            nav_set: nav_cap::BOOT_SOURCE_SET,
            cap_vel: None,
            flow_check: Default::default(),
            extnav: None,
            operator_took_ms: None,
            swarm_resumed: false,
            reposition_held: false,
            last_tick_ms: None,
            setup_needed: None,
            setup_step: None,
            setup_abort: None,
            setup_lift: Default::default(),
            land_sequence: false,
            land_start_ms: None,
            epoch_offset_ms: 0,
            sim_speed: None,
            tuning_axes: [0.0; 4],
            out: Vec::new(),
        }
    }

    /// Take everything produced since the last drain.
    pub fn drain(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub fn owner(&self) -> Owner {
        self.auth.owner()
    }

    fn tx(&self) -> Tx {
        Tx {
            sysid: self.fc.sysid,
            compid: self.fc.compid,
        }
    }

    fn family(&self) -> Family {
        self.fc.family()
    }

    fn mav(&mut self, m: MavMessage) {
        self.out.push(Out::Mav(Box::new(m)));
    }

    /// Command an FC mode. Every pilot-initiated mode command is logged with
    /// the code site that asked for it.
    #[track_caller]
    fn set_mode(&mut self, mode: u32, now_ms: u64) {
        let site = std::panic::Location::caller();
        tracing::info!(
            target: "ados_pilot",
            mode = %self.family().mode_name(mode),
            reason = %format_args!("{}:{}", site.file(), site.line()),
            "pilot_mode_command"
        );
        self.own_mode = Some((mode, now_ms));
        let m = self.tx().set_mode(mode);
        self.mav(m);
    }

    fn set_owner(&mut self, owner: Owner, reason: &str) {
        self.fc_hold = None;
        if owner != Owner::Pilot {
            self.landing = false;
            self.sup.climb = None;
        }
        if let Some(r) = self.auth.set_owner(owner, reason) {
            self.out.push(Out::Revoked(r));
        }
    }

    fn revoke(&mut self, reason: &str) {
        if let Some(r) = self.auth.revoke(reason) {
            self.out.push(Out::Revoked(r));
        }
    }

    /// The operator took the vehicle at `now_ms`.
    pub(crate) fn note_operator_took(&mut self, now_ms: u64) {
        self.operator_took_ms = Some(now_ms);
        self.swarm_resumed = false;
    }

    fn mode_is_ours(&self, mode: u32, now_ms: u64) -> bool {
        self.own_mode
            .is_some_and(|(m, t)| m == mode && now_ms.saturating_sub(t) < OWN_MODE_WINDOW_MS)
    }

    fn in_guided(&self) -> bool {
        self.fc.custom_mode == self.family().guided()
    }

    fn pos(&self, now_ms: u64) -> Option<[f32; 3]> {
        self.fc.fresh_local(now_ms).map(|p| [p.n, p.e, p.d])
    }

    fn pos_ne(&self, now_ms: u64) -> Option<V2> {
        self.pos(now_ms).map(|p| [p[0], p[1]])
    }

    /// The heading, radians; `None` while the attitude is stale.
    fn yaw(&self, now_ms: u64) -> Option<f32> {
        self.fc.fresh_attitude(now_ms).map(|a| a.yaw)
    }

    /// Height above ground per `pilot.height_ref` ([`FcState::height`]).
    pub fn agl(&self, now_ms: u64) -> Option<f32> {
        match self.settings.pilot.height_ref {
            HeightRef::Agl => self.fc.height(now_ms).map(|h| h.0),
            HeightRef::Ekf => self.fc.ekf_height(now_ms),
        }
    }

    /// The height above ground is no longer known well enough to descend on:
    /// the ground was last measured too far back.
    fn height_unknown(&self, now_ms: u64) -> bool {
        self.settings.pilot.height_ref == HeightRef::Agl && self.fc.ground_lost(now_ms)
    }

    /// The obstacle margin flown: a skill goal's own, else the configured
    /// one, either held to the place class's floor.
    fn margin(&self) -> f32 {
        let p = &self.settings.pilot;
        self.auth
            .lease()
            .and_then(|l| l.goal.as_ref())
            .and_then(|g| g.margin_m)
            .map_or_else(|| p.effective_margin_m(), |m| p.floored_margin_m(m))
    }

    /// The brake's geometry with obstacle margin `margin`: the vehicle's
    /// configured outer extent, else the default body radius.
    fn brake_geom(&self, margin: f32) -> control::BrakeGeom {
        control::BrakeGeom {
            margin,
            body_m: self.settings.pilot.body_radius_m(),
        }
    }
}

#[cfg(test)]
mod tests;
