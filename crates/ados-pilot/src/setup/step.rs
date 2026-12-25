//! The step contract and the context every step runs with.

use ados_protocol::mavlink::ardupilotmega::MavMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::adapters::Adapter;
use super::fcstate::FcState;
use super::flight::Hop;
use super::out::Outbox;
use super::params::ParamStore;
use super::schema::{Action, StepState, StepView, WizardId};

/// What the pilot tells the setup engine each tick.
#[derive(Debug, Clone, Default)]
pub struct PilotInputs {
    /// Operator's shaped axes `[roll, pitch, thr, yaw]` (contract C1 signs).
    pub axes: [f32; 4],
    /// When the axes were last updated; `None` = no stick session.
    pub axes_ms: Option<u64>,
    /// The pilot's link-loss detector fired (no surface for `pilot.link_loss_s`).
    pub link_lost: bool,
    /// Blocking pilot readiness items other than `setup_needed` (message keys).
    pub readiness_blockers: Vec<String>,
    /// `pilot.place_class`: what the `ados_profile` step writes for a row
    /// with a confined bound (`SRTL_ACCURACY`).
    pub place_class: ados_protocol::pilot::PlaceClass,
    /// `pilot.rc_receiver`: with `absent` the `ados_profile` step writes the
    /// RC failsafe off and the FC fence ([`crate::no_rc::profile`]).
    pub rc_receiver: ados_protocol::pilot::RcReceiver,
    /// The obstacle margin the pilot flies (`None`: the default's): the
    /// `ados_profile` step writes the FC's proximity stop inside it
    /// ([`crate::fc_profile::fc_avoid_margin_m`]).
    pub obstacle_margin_m: Option<f32>,
    /// `pilot.supervised_liftoff`: an ArduPilot multirotor's take-off is the
    /// supervised lift-off, not the FC's own NAV_TAKEOFF.
    pub supervised_liftoff: bool,
    /// The airframe's learned trim (`None`: the lift-off probes for it).
    pub liftoff_trim: Option<crate::airframe::Trim>,
    /// The hover thrust the lift-off ramps against, as the pilot's launch
    /// uses it (the learned hover, else `MOT_THST_HOVER`).
    pub liftoff_hover: f32,
    /// The operator (or the pilot's link-loss watch) stops the take-off
    /// while it is still on the ground.
    pub lift_stop: Option<crate::liftoff::Stop>,
    /// The height above home the swarm has this vehicle return at; `None`
    /// outside a swarm.
    pub return_layer_m: Option<f32>,
}

/// Values carried between steps and persisted per aircraft.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WizardData {
    pub frame_class: Option<u8>,
    pub frame_type: Option<u8>,
    pub wing: Option<String>,
    pub prop_in: Option<f32>,
    pub motor_kv: Option<f32>,
    pub cells: Option<f32>,
    pub chemistry: Option<String>,
    pub notch_deferred: bool,
    pub hover_throttle: Option<f32>,
    /// First-hover attitude error RMS `[roll, pitch]` (deg).
    pub baseline_att_err_deg: Option<[f32; 2]>,
    /// First-hover step-response overshoot is not measured; verify compares
    /// its own box against these first-hover tracking numbers.
    pub baseline_track_err_deg: Option<[f32; 2]>,
    pub snapshot: Option<String>,
    /// The open area the operator confirmed, for this session only: who
    /// walked into the field since is not known tomorrow.
    #[serde(skip)]
    pub area: Option<super::takeoff_gate::AreaClear>,
    /// Tuning-box centre `(n, e)` in LOCAL_NED. Set at the run's first
    /// take-off and never persisted: a box from another flight (another
    /// field, or a local origin from another boot) would aim the loiters at
    /// that place and measure drift from it.
    #[serde(skip)]
    pub box_center: Option<[f32; 2]>,
    pub autotune_yaw_pending: bool,
    /// Tuning-box centre as `(lat, lon)` degE7, for fixed-wing loiters. Per
    /// run, like `box_center`.
    #[serde(skip)]
    pub box_latlon: Option<(i32, i32)>,
    /// Measured cruise throttle (%), first flight.
    pub cruise_throttle: Option<f32>,
    /// Airframe health for this aircraft: the learned trim, hover throttle
    /// and motor headroom, and whether its last supervised lift-off stopped
    /// for a saturated motor. Kept by the pilot, filed here.
    pub airframe: Option<crate::airframe::Record>,
}

/// Everything a step may read or drive during one call.
pub struct Cx<'a> {
    pub now: u64,
    pub wizard: WizardId,
    pub fc: &'a FcState,
    pub params: &'a mut ParamStore,
    pub out: &'a mut Outbox,
    pub data: &'a mut WizardData,
    pub adapter: Adapter,
    pub inputs: &'a PilotInputs,
    /// `true` when the `ground` wizard has completed for this aircraft.
    pub ground_done: bool,
    /// Body of the parameter snapshot taken before this aircraft's first
    /// parameter-changing step, for "Revert gains".
    pub snapshot: Option<&'a str>,
}

/// The mutable part of a step's view, shared by every step.
#[derive(Debug, Clone)]
pub struct StepCore {
    pub state: StepState,
    pub progress: Option<f32>,
    pub args: Map<String, Value>,
    pub image: Option<String>,
    pub live: Map<String, Value>,
    pub actions: Vec<Action>,
    pub blockers: Vec<String>,
    pub result: Option<Map<String, Value>>,
    /// Body text variant (`.plane`, `.px4`, …) appended to the body key.
    pub body_variant: Option<&'static str>,
    /// Sub-state the body text names (`setup.<step>.body.<phase>`), when set
    /// it replaces the variant.
    pub phase_key: Option<String>,
}

impl Default for StepCore {
    fn default() -> Self {
        StepCore {
            state: StepState::Pending,
            progress: None,
            args: Map::new(),
            image: None,
            live: Map::new(),
            actions: Vec::new(),
            blockers: Vec::new(),
            result: None,
            body_variant: None,
            phase_key: None,
        }
    }
}

impl StepCore {
    pub fn running(&mut self) {
        self.state = StepState::Running;
        self.actions.clear();
    }

    pub fn wait_user(&mut self, actions: Vec<Action>) {
        self.state = StepState::WaitingUser;
        self.actions = actions;
    }

    pub fn done(&mut self, result: Map<String, Value>) {
        self.state = StepState::Done;
        self.progress = Some(1.0);
        self.actions.clear();
        self.result = Some(result);
    }

    pub fn fail(&mut self, blocker: &str) {
        self.state = StepState::Failed;
        self.actions = vec![Action::primary("retry")];
        self.blockers = vec![blocker.to_string()];
    }

    pub fn skip(&mut self, reason: &str) {
        self.state = StepState::Skipped;
        self.actions.clear();
        self.result = Some(super::schema::obj([("reason", Value::from(reason))]));
    }

    pub fn set_live(&mut self, key: &str, v: impl Into<Value>) {
        self.live.insert(key.to_string(), v.into());
    }

    pub fn view(&self, wizard: WizardId, step: &str) -> StepView {
        let body = match (&self.phase_key, self.body_variant) {
            (Some(p), _) => format!("setup.{step}.body.{p}"),
            (None, Some(v)) => format!("setup.{step}.body.{v}"),
            (None, None) => format!("setup.{step}.body"),
        };
        StepView {
            wizard,
            step: step.to_string(),
            title_key: format!("setup.{step}.title"),
            body_key: body,
            args: self.args.clone(),
            image: self.image.clone(),
            state: self.state,
            progress: self.progress,
            live: self.live.clone(),
            actions: self.actions.clone(),
            blockers: self.blockers.clone(),
            result: self.result.clone(),
        }
    }
}

/// Errors an action returns (`setup.err.<code>`).
pub type ActErr = &'static str;

pub trait Step: Send {
    fn id(&self) -> &'static str;
    fn core(&self) -> &StepCore;
    fn core_mut(&mut self) -> &mut StepCore;

    /// `Some(reason)` when this step does not apply to this aircraft; the
    /// engine marks it skipped with `setup.blocker.<reason>`.
    fn skip_reason(&self, _cx: &Cx) -> Option<&'static str> {
        None
    }

    /// The operator may skip it.
    fn optional(&self) -> bool {
        false
    }

    /// The step flies: the air abort monitor applies.
    fn flight(&self) -> bool {
        false
    }

    /// Operator sticks are blended in (AUTOTUNE) rather than a takeover.
    fn blends_sticks(&self) -> bool {
        false
    }

    /// The lowest height (m above take-off) the step's current phase may fly
    /// at, while it should be cruising rather than taking off or landing. The
    /// air abort monitor aborts `altitude_floor` below it, and
    /// `ground_contact` once the aircraft is on (or within a metre of) the
    /// ground.
    fn flight_floor(&self, _cx: &Cx) -> Option<f32> {
        None
    }

    /// `action` leads to a take-off: it is refused on the ground while a
    /// take-off condition fails ([`super::takeoff_gate::refusal`]).
    fn takes_off(&self, action: &str) -> bool {
        action == "start"
    }

    /// The step's take-off, hold and landing, for a step that flies one.
    fn hop(&self) -> Option<&Hop> {
        None
    }

    fn hop_mut(&mut self) -> Option<&mut Hop> {
        None
    }

    fn begin(&mut self, cx: &mut Cx);
    fn on_msg(&mut self, _msg: &MavMessage, _cx: &mut Cx) {}
    fn tick(&mut self, cx: &mut Cx);
    fn action(&mut self, id: &str, args: &Map<String, Value>, cx: &mut Cx) -> Result<(), ActErr>;

    /// `retry` on a failed step: back to the step's first screen, so the
    /// operator sees the instructions again and starts it from there.
    fn retry(&mut self, cx: &mut Cx) {
        self.begin(cx);
    }

    /// Stop whatever the step is doing (the engine handles landing).
    fn abort(&mut self, _cx: &mut Cx) {}

    /// The engine skipped this step with `reason`.
    fn on_skipped(&mut self, _reason: &str, _cx: &mut Cx) {}
}

/// A numeric argument.
pub fn arg_f32(args: &Map<String, Value>, key: &str) -> Option<f32> {
    args.get(key).and_then(Value::as_f64).map(|v| v as f32)
}

pub fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// `id`/`core`/`core_mut` for a step struct with a `core: StepCore` field.
macro_rules! step_core {
    ($id:literal) => {
        fn id(&self) -> &'static str {
            $id
        }
        fn core(&self) -> &$crate::setup::step::StepCore {
            &self.core
        }
        fn core_mut(&mut self) -> &mut $crate::setup::step::StepCore {
            &mut self.core
        }
    };
}
pub(crate) use step_core;

/// Give up on a rebooting FC after this long (reboot plus a full parameter
/// download).
const REBOOT_TIMEOUT_MS: u64 = 120_000;

/// What a reboot wait reports each tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rebooted {
    Waiting,
    /// The FC is back with its parameter table.
    Back,
    /// The FC did not come back in time.
    Lost,
}

/// The reboot command is sent again after this long with the FC still
/// running, and at most this many times: one that went out while the link
/// dropped a frame rebooted nothing.
const REBOOT_RESEND_MS: u64 = 10_000;
const REBOOT_SENDS: u32 = 3;

/// Reboots the FC and waits for it to come back with its parameter table.
/// Only a new start counts as back ([`FcState::booted_since`]): an FC that
/// never took the command still runs on its old boot-time values.
#[derive(Debug, Clone, Default)]
pub struct Reboot {
    /// When the reboot was first asked for, and last.
    sent_ms: Option<(u64, u64)>,
    sends: u32,
    requested_params: bool,
}

impl Reboot {
    pub fn start(&mut self, cx: &mut Cx) {
        cx.out.reboot();
        *self = Self {
            sent_ms: Some((cx.now, cx.now)),
            sends: 1,
            requested_params: false,
        };
    }

    pub fn active(&self) -> bool {
        self.sent_ms.is_some()
    }

    pub fn tick(&mut self, cx: &mut Cx) -> Rebooted {
        let Some((first, last)) = self.sent_ms else {
            return Rebooted::Back;
        };
        if cx.now.saturating_sub(first) > REBOOT_TIMEOUT_MS {
            self.sent_ms = None;
            return Rebooted::Lost;
        }
        if !cx.fc.booted_since(first) {
            let still_running = cx.fc.link_alive(cx.now);
            if still_running
                && self.sends < REBOOT_SENDS
                && cx.now.saturating_sub(last) >= REBOOT_RESEND_MS
            {
                cx.out.reboot();
                self.sent_ms = Some((first, cx.now));
                self.sends += 1;
            }
            return Rebooted::Waiting;
        }
        if !self.requested_params {
            self.requested_params = true;
            let mut msgs = Vec::new();
            cx.params.request_all(&mut msgs, cx.now);
            cx.out.msgs.extend(msgs);
            return Rebooted::Waiting;
        }
        if cx.params.complete() {
            self.sent_ms = None;
            return Rebooted::Back;
        }
        Rebooted::Waiting
    }
}

/// Waits for queued parameter writes. `Some(Ok)` when all landed,
/// `Some(Err(names))` when some failed, `None` while in flight.
pub fn writes_settled(cx: &mut Cx) -> Option<Result<(), Vec<String>>> {
    if !cx.params.idle() {
        return None;
    }
    let failed = cx.params.take_failed();
    Some(if failed.is_empty() {
        Ok(())
    } else {
        Err(failed)
    })
}
