//! Client requests: sticks sessions, actions, leases, gotos and swarm goals.

use ados_protocol::pilot::{
    ActionResult, AvoidState, Holder, LeaseReply, Owner, Request, VehicleClass,
};

use super::action_log::ActionKey;
use super::{Pilot, Reply, SwarmGoal};

impl Pilot {
    /// Handle one client request with no surface instance id.
    pub fn on_request(&mut self, req: Request, now_ms: u64) -> Reply {
        self.on_request_from(req, None, now_ms)
    }

    /// Handle one client request from surface instance `sid` (the frame's
    /// `sid`, [`ados_protocol::pilot::surface_sid`]).
    pub fn on_request_from(&mut self, req: Request, sid: Option<&str>, now_ms: u64) -> Reply {
        match req {
            Request::Input(i) if self.sticks_refusal().is_some() => {
                // The link stays heard, so refusing is not a link loss.
                self.fs.timers.on_surface(now_ms);
                self.fs.timers.instances.heard(sid, &i.src, now_ms);
                Reply::Action(ActionResult {
                    name: "input".into(),
                    id: None,
                    ok: false,
                    err: self.sticks_refusal().map(Into::into),
                })
            }
            Request::Input(i) => {
                // Every frame from an operator instance keeps its own
                // link-loss watch alive.
                self.fs.timers.instances.heard(sid, &i.src, now_ms);
                self.fs.timers.instances.session(sid, i.session);
                // Only the owner's newer frames keep its sticks alive; a
                // late, reordered or other surface's frame still shows the
                // operator link is up.
                match self
                    .sessions
                    .offer(&i.src, i.session, i.seq, i.axes, i.buttons, now_ms)
                {
                    crate::flows::Accept::Accepted => {
                        self.fs.on_input(now_ms);
                    }
                    crate::flows::Accept::OtherSession | crate::flows::Accept::Stale => {
                        self.fs.timers.on_surface(now_ms);
                    }
                }
                Reply::None
            }
            Request::Release { src, session } => {
                self.fs.timers.on_surface(now_ms);
                self.fs.timers.instances.heard(sid, &src, now_ms);
                // A pad put away never stops the climb a return begins with.
                if self.sessions.release(&src, session, now_ms)
                    && self.owner() == Owner::Pilot
                    && self.sup.climb.is_none()
                {
                    self.brake_hold(None);
                }
                Reply::None
            }
            Request::SessionTake { src, session } => {
                self.fs.timers.on_surface(now_ms);
                self.fs.timers.instances.heard(sid, &src, now_ms);
                self.fs.timers.instances.session(sid, session);
                if self.sticks_refusal().is_none() {
                    self.sessions.take(&src, session, now_ms);
                }
                Reply::None
            }
            Request::Hb { src } => {
                self.fs.timers.on_surface(now_ms);
                self.fs.timers.instances.heard(sid, &src, now_ms);
                Reply::None
            }
            Request::Bye { src } => {
                self.on_bye(&src, sid);
                Reply::None
            }
            Request::Action(a) => {
                // Agent-internal sources are not an operator surface, and
                // neither is `/api/command` (`api`: one-shot requests from
                // the terminal UI or a node view, with no link that keeps
                // talking): none of them starts or refreshes the operator
                // link-loss timer.
                if !matches!(a.src.as_str(), "plugin-host" | "router" | "setup" | "api") {
                    self.fs.timers.on_surface(now_ms);
                    self.fs.timers.instances.heard(sid, &a.src, now_ms);
                }
                if let Some(reply) = self.recent.repeated(&a, sid, now_ms) {
                    return reply;
                }
                let key = ActionKey::of(&a, sid);
                let res = self.action(&a.name, a.args.as_ref(), now_ms);
                if res.is_ok() {
                    self.hold_repositions(&a.name);
                }
                let result = ActionResult {
                    name: a.name,
                    id: a.id,
                    ok: res.is_ok(),
                    err: res.err(),
                };
                let reply = self.reply_or_defer(result);
                if let Some(key) = key {
                    self.recent.record(key, &reply, now_ms);
                }
                reply
            }
            Request::LeaseAcquire {
                holder,
                kind,
                activated_ms,
            } => Reply::Lease(self.lease_acquire(holder, &kind, activated_ms, now_ms)),
            Request::LeaseRelease { lease_id } => {
                if self.auth.release(lease_id) {
                    self.brake_hold(None);
                    self.skill_ended(now_ms);
                }
                Reply::None
            }
            Request::Goal { lease_id, goal } => {
                self.auth.goal(lease_id, goal, now_ms);
                Reply::None
            }
            Request::Goto { n, e, d, .. } => {
                // The router's redirect of a ground station's reposition: it
                // never pulls the FC out of its failsafe RTL or land, nor the
                // vehicle out of the operator's Pause, Land or Return (the
                // router answers the sender TEMPORARILY_REJECTED).
                if !self.fc_failsafe && !self.reposition_held {
                    self.start_goto([n, e, d], now_ms);
                }
                Reply::None
            }
            Request::SwarmGoal { vn, ve, vd, yaw } => self.answer_swarm(SwarmGoal {
                vel: [vn, ve, vd],
                yaw,
                at_ms: now_ms,
            }),
            Request::ViewDemand(v) => {
                self.view = v;
                Reply::None
            }
            Request::Feed { topic, payload } => {
                let json = serde_json::to_value(&payload).unwrap_or_default();
                self.on_feed(&topic, &json, now_ms);
                Reply::None
            }
            Request::Subscribe | Request::Other { .. } => Reply::None,
        }
    }

    /// Why no operator sticks are taken. An accelerated (or unpaced)
    /// simulation: no operator flies it. A VTOL: ArduPlane drops the setpoints
    /// they fly on; only the setup engine reads them, to end its flight.
    fn sticks_refusal(&self) -> Option<&'static str> {
        if self.sim_speed.is_some_and(|s| (s - 1.0).abs() > 1e-3) {
            return Some("sim_speed");
        }
        let dropped = matches!(
            self.fc.vehicle_class(),
            VehicleClass::Vtol | VehicleClass::Surface
        );
        (dropped && self.owner() != Owner::Tuning).then_some("vehicle_class")
    }

    fn lease_acquire(
        &mut self,
        holder: Holder,
        kind: &str,
        activated_ms: Option<u64>,
        now_ms: u64,
    ) -> LeaseReply {
        let refuse = |err: &str, holder: Option<Holder>| LeaseReply {
            ok: false,
            lease_id: None,
            err: Some(err.to_owned()),
            holder,
        };
        if kind != "motion" {
            return refuse("unknown_kind", None);
        }
        if !self.fc.armed {
            return refuse("disarmed", None);
        }
        if let Some(err) = self.fc.unflown() {
            return refuse(err, None);
        }
        if self.fc.vehicle_class() != VehicleClass::Multirotor {
            return refuse("vehicle_class", None);
        }
        // A skill flies close to what it cannot see: with no obstacle sensor
        // it flies only where the operator turned avoidance off.
        if self.obstacle_data_state(now_ms) == Some(AvoidState::Unavailable) {
            return refuse("no_obstacle_data", None);
        }
        if self.pos(now_ms).is_none() {
            return refuse("not_guided_capable", None);
        }
        // A skill or the swarm never pulls the FC out of an RTL or land it
        // flies on its own; only the operator's mode change (the Mode sheet,
        // Hand to FC) ends it.
        if self.fc_failsafe {
            return refuse("failsafe", None);
        }
        // Nor out of a return or landing it flies for the pilot (a link-loss
        // or operator return): a GUIDED switch would cancel it.
        if self.fc_returns_or_lands() {
            return refuse("failsafe", None);
        }
        // With no RC transmitter, a lost operator instance blocks a new
        // skill until it speaks again (or the vehicle lands).
        if !self.settings.pilot.rc_receiver.is_present() {
            if let Some(src) = self.fs.timers.instances.unrecovered() {
                tracing::info!(target: "ados_pilot", src, "lease_refused_link_loss_unrecovered");
                return refuse("link_loss_unrecovered", None);
            }
        }
        // A skill's goals fly on the estimate.
        if self.position_unverified(now_ms).is_some() {
            return refuse("position_unverified", None);
        }
        if self.touchdown.floor_d.is_some() {
            return refuse("landed", None);
        }
        if self.owner() == Owner::Tuning {
            return refuse("busy", None);
        }
        // Once the operator took the vehicle, only a skill they switched on
        // since then gets it.
        if let Some(took) = self.operator_took_ms {
            let activated = activated_ms.and_then(|t| self.on_pilot_clock(t, now_ms));
            if activated.is_none_or(|t| t <= took) {
                return refuse("operator_hold", None);
            }
        }
        match self.auth.grant(holder, now_ms) {
            Ok(id) => {
                if !self.in_guided() {
                    let g = self.family().guided();
                    self.set_mode(g, now_ms);
                }
                self.landing = false;
                self.goto = None;
                self.swarm = None;
                self.plan_ms = 0;
                self.on_skill_granted(now_ms);
                LeaseReply {
                    ok: true,
                    lease_id: Some(id),
                    err: None,
                    holder: None,
                }
            }
            Err((_, h)) => refuse("busy", h),
        }
    }

    /// Host CLOCK_MONOTONIC `mono_ms` on the pilot's clock, which counts from
    /// its own start and, on a simulator, at the simulator's pace. `None`
    /// while the pilot has no host clock.
    fn on_pilot_clock(&self, mono_ms: u64, now_ms: u64) -> Option<u64> {
        let mono_now = (self.mono_ns)() / 1_000_000;
        if mono_now == 0 {
            return None;
        }
        let age = mono_now.saturating_sub(mono_ms);
        let age = self.sim_speed.map_or(age, |s| (age as f64 * s) as u64);
        Some(now_ms.saturating_sub(age))
    }

    /// The FC flies the pilot's local setpoints: ArduCopter. ArduPlane drops
    /// them, and the pilot flies no other firmware.
    pub(super) fn flies_setpoints(&self) -> bool {
        self.fc.unflown().is_none() && self.fc.vehicle_class() == VehicleClass::Multirotor
    }

    /// After the operator's action `name`: a ground station's goto stream
    /// does not undo their Pause, Land or Return, until another of their
    /// actions moves the vehicle on.
    fn hold_repositions(&mut self, name: &str) {
        match name.split(':').next() {
            Some("pause" | "land" | "rth") => self.reposition_held = true,
            Some(
                "take_control" | "hand_to_fc" | "goto" | "launch" | "takeoff" | "resume"
                | "swarm_resume" | "vtol",
            ) => self.reposition_held = false,
            _ => {}
        }
    }

    /// A ground station's redirected reposition is refused.
    pub(super) fn goto_held(&self) -> bool {
        self.reposition_held || !self.flies_setpoints()
    }

    pub(super) fn start_goto(&mut self, target: [f32; 3], now_ms: u64) {
        if !self.fc.armed || self.landed() || self.fc_failsafe || !self.flies_setpoints() {
            return;
        }
        if self.position_unverified(now_ms).is_some() {
            return;
        }
        // A tuning flight keeps the vehicle; with unknown obstacles, or no
        // obstacle sensor while avoid is on, no new goto is flown.
        if matches!(self.owner(), Owner::Tuning) || self.obstacle_data_state(now_ms).is_some() {
            return;
        }
        self.aim_goto(target);
        self.set_owner(Owner::Goto, "goto");
        if !self.in_guided() {
            let g = self.family().guided();
            self.set_mode(g, now_ms);
        }
        self.plan_ms = 0;
    }

    /// Brake to a hold as `pilot`. While an operator stick session owns the
    /// vehicle, the reference flown so far brakes on the stick limits from
    /// its own velocity and acceleration; otherwise the hold model starts
    /// from the vehicle's velocity and brakes on the profile limits, as in
    /// 0.117.
    pub(super) fn brake_hold(&mut self, reason: Option<&str>) {
        if matches!(
            self.owner(),
            Owner::Idle | Owner::FcMode | Owner::MissionFc | Owner::Tuning
        ) {
            return;
        }
        self.set_owner(Owner::Pilot, reason.unwrap_or("brake"));
        self.goto = None;
        self.swarm = None;
        self.sup.climb = None;
        let now_ms = self.last_tick_ms.unwrap_or(0);
        let v = self
            .fc
            .fresh_local(now_ms)
            .map(|p| [p.vn, p.ve])
            .unwrap_or([0.0, 0.0]);
        self.mr.engage(v);
        self.hold_reason = reason.map(str::to_owned);
    }
}
