//! The flight-controller setup and tuning engine.
//!
//! Two wizards, `ground` (stationary, no props spinning) and `air` (flown by
//! the pilot, the operator able to take over at any time), whose steps
//! surfaces render generically from [`schema::StepView`]. Each step can also
//! run on its own later. State persists per FC (AUTOPILOT_VERSION `uid`), and
//! every parameter is snapshotted before the first parameter-changing step.
//!
//! [`Engine`] is a pure state machine: FC frames in, a tick, requests in;
//! MAVLink frames and pilot effects out through [`out::Outbox`].
//! [`service`] wires it to the pilot daemon.

pub mod adapters;
mod air_abort;
pub mod doublets;
pub mod fcstate;
pub mod flight;
pub mod measure;
mod ops;
pub mod out;
pub mod params;
mod report;
mod resume;
mod return_height;
mod revert;
mod run;
pub mod schema;
pub mod service;
pub mod statustext;
pub mod step;
pub mod steps;
pub mod store;
pub mod takeoff_gate;

#[cfg(test)]
mod fake_fc;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use ados_protocol::mavlink::ardupilotmega::{MavMessage, MavType};
use ados_protocol::mavlink::MavHeader;
use serde_json::{json, Map, Value};

use adapters::{Adapter, Mode};
use fcstate::{Class, FcState, Fw, IdSource};
use out::{Effect, Outbox};
use params::ParamStore;
use schema::{
    Action, Report, Running, SetupView, StepState, StepView, StreamFrame, WizardId, WizardState,
    WizardView,
};
use step::{Cx, PilotInputs, Step, WizardData};
use store::{iso_utc, AircraftState, Store};

/// Step frames go out at 5 Hz while a wizard runs.
pub const STREAM_PERIOD_MS: u64 = 200;
/// Air abort thresholds.
pub const ABORT_BATTERY_PCT: i8 = 30;
pub const ABORT_WIND_MPS: f32 = 8.0;
/// Operator stick deflection that takes over a non-blending air step.
pub const TAKEOVER_AXIS: f32 = 0.3;
/// A mode the wizard commanded within this long (ms), or its last one, is
/// its own: any other return or landing the FC flies is the FC's failsafe.
const OWN_MODE_MS: u64 = 5000;
/// The pilot state names the last air abort for this long (ms).
pub const ABORT_SHOW_MS: u64 = 120_000;
/// PreArm texts count for `setup_needed` this long: ArduPilot repeats its
/// PreArm failures every 30 s, so the item holds between repeats.
const PREARM_WINDOW_MS: u64 = 35_000;
/// AUTOPILOT_VERSION message id.
const MSG_AUTOPILOT_VERSION: u32 = 148;
/// Wait this long after AUTOPILOT_VERSION before filing under an identity, so
/// the raw frame's `uid2` (a separate channel) is in.
const IDENTITY_SETTLE_MS: u64 = 300;
/// A put-back journal that did not reach the disk is filed again after this
/// long, when no temporary write waits for it.
const JOURNAL_RETRY_MS: u64 = 1000;

/// The `setup_needed` readiness item: its message and the ground step that
/// settles it (the item's `fix`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupNeed {
    pub msg: String,
    pub step: String,
}

struct Run {
    wizard: WizardId,
    steps: Vec<Box<dyn Step>>,
    idx: usize,
    /// Only this one step (Settings › Aircraft setup re-run), `preflight`
    /// before a flight step whose open area is not confirmed here.
    single: bool,
    /// A VTOL has flown (or begun) a transition in this run. It comes back
    /// to a hover anywhere on its fixed-wing loiter, so from then on its
    /// drift limit stays the plane's box, in the hover too.
    fw_flown: bool,
    /// The operator (or a lost link) ended the run while its take-off is
    /// still on the ground: it spins down first, then the run aborts with
    /// this reason and takeover.
    stopping: Option<(&'static str, bool)>,
    /// The step to go on with once `preflight` has passed again.
    resume_at: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tuning {
    None,
    Requested,
    Held,
}

/// The landing or return an air abort flies.
struct AbortFlight {
    hop: flight::Hop,
    plane: bool,
}

pub struct Engine {
    store: Store,
    fc: FcState,
    params: ParamStore,
    out: Outbox,
    inputs: PilotInputs,
    /// `Some` once the FC's uid is known.
    uid: Option<String>,
    uid_source: Option<IdSource>,
    state: AircraftState,
    snapshot_body: Option<String>,
    run: Option<Run>,
    tuning: Tuning,
    abort_flight: Option<AbortFlight>,
    loading: bool,
    version_asked_ms: u64,
    last_stream_ms: u64,
    wizard_dirty: bool,
    /// The owner reported by the pilot is `tuning`.
    pilot_tuning: bool,
    epoch_offset_ms: u64,
    /// Modes the wizard commanded and when (see [`OWN_MODE_MS`]).
    own_modes: Vec<(u32, u64)>,
    /// STATUSTEXT cursor of the failsafe check.
    fs_text_cursor: u64,
    /// The FC mode the failsafe check saw last, to tell a mode it enters.
    fs_mode_seen: Option<u32>,
    /// The last air abort's blocker key and when (see [`Engine::last_abort`]).
    last_abort: Option<(String, u64)>,
    /// See [`JOURNAL_RETRY_MS`].
    journal_retry_ms: u64,
    /// The snapshot restore under way, or the last one's outcome.
    revert: Option<revert::Job>,
}

/// The vehicle class from the heartbeat type and `Q_ENABLE`.
pub fn vehicle_class(mav_type: MavType, q_enable: Option<f32>) -> Class {
    use MavType::*;
    match mav_type {
        MAV_TYPE_FIXED_WING => {
            if q_enable.unwrap_or(0.0) >= 1.0 {
                Class::Vtol
            } else {
                Class::Fixedwing
            }
        }
        MAV_TYPE_VTOL_TAILSITTER_DUOROTOR
        | MAV_TYPE_VTOL_TAILSITTER_QUADROTOR
        | MAV_TYPE_VTOL_TILTROTOR
        | MAV_TYPE_VTOL_FIXEDROTOR
        | MAV_TYPE_VTOL_TAILSITTER
        | MAV_TYPE_VTOL_TILTWING
        | MAV_TYPE_VTOL_RESERVED5 => Class::Vtol,
        _ => Class::Multirotor,
    }
}

/// A mode an ArduPilot failsafe action selects. Copter: RTL, SMART_RTL,
/// AUTO_RTL, LAND and BRAKE. Plane and QuadPlane: RTL, QRTL and QLAND, plus
/// CIRCLE (the short failsafe, `FS_SHORT_ACTN` 0/1) and FBWA (the glide
/// either failsafe selects with action 2). Entered without the wizard
/// commanding it, it is the FC's failsafe or the pilot's switch, and the
/// wizard never commands over it.
fn fc_failsafe_mode(class: Class, mode: u32) -> bool {
    use crate::modes::{plane, Family};
    match class {
        Class::Multirotor => Family::Copter.is_failsafe_mode(mode),
        Class::Fixedwing | Class::Vtol => {
            Family::Plane.is_failsafe_mode(mode) || matches!(mode, plane::CIRCLE | plane::FBWA)
        }
    }
}

fn reply_err(err: &str) -> Value {
    json!({"ok": false, "err": err})
}

/// An optional step offers `skip` beside its first action (`fresh`: just
/// begun or retried) and beside `retry` once it has failed, so a failure
/// never strands the wizard on a step the aircraft does not need.
fn offer_skip(step: &mut dyn Step, fresh: bool) {
    let state = step.core().state;
    let wants = state == StepState::Failed || fresh && state == StepState::WaitingUser;
    if wants && step.optional() && !step.core().actions.iter().any(|a| a.id == "skip") {
        step.core_mut().actions.push(Action::secondary("skip"));
    }
}

impl Engine {
    pub fn new(dir: impl Into<PathBuf>, epoch_offset_ms: u64) -> Self {
        Engine {
            store: Store::new(dir.into()),
            fc: FcState::new(),
            params: ParamStore::new(),
            out: Outbox::new(),
            inputs: PilotInputs::default(),
            uid: None,
            uid_source: None,
            state: AircraftState {
                v: 1,
                ..Default::default()
            },
            snapshot_body: None,
            run: None,
            tuning: Tuning::None,
            abort_flight: None,
            loading: false,
            version_asked_ms: 0,
            last_stream_ms: 0,
            wizard_dirty: false,
            pilot_tuning: false,
            epoch_offset_ms,
            own_modes: Vec::new(),
            fs_text_cursor: 0,
            fs_mode_seen: None,
            last_abort: None,
            journal_retry_ms: 0,
            revert: None,
        }
    }

    pub fn fc(&self) -> &FcState {
        &self.fc
    }

    pub fn params(&self) -> &ParamStore {
        &self.params
    }

    pub fn outbox(&mut self) -> &mut Outbox {
        &mut self.out
    }

    fn iso(&self, now: u64) -> String {
        iso_utc(self.epoch_offset_ms + now)
    }

    pub fn adapter(&self) -> Option<Adapter> {
        let fw = self.fc.firmware()?;
        let class = vehicle_class(self.fc.mav_type?, self.params.get("Q_ENABLE"));
        Some(Adapter::new(fw, class))
    }

    fn running(&self) -> bool {
        self.run.is_some() || self.abort_flight.is_some()
    }

    /// The running step's take-off has motors running on the ground.
    pub fn lifting_on_ground(&self) -> bool {
        self.run
            .as_ref()
            .and_then(|r| r.steps.get(r.idx))
            .and_then(|s| s.hop())
            .is_some_and(flight::Hop::lifting_on_ground)
    }

    // ---------------------------------------------------------------- FC in

    pub fn on_fc(&mut self, sysid: u8, compid: u8, msg: &MavMessage, now: u64) {
        let header = MavHeader {
            system_id: sysid,
            component_id: compid,
            sequence: 0,
        };
        let was_linked = self.fc.heartbeat_ms.is_some();
        self.fc.ingest(&header, msg, now);
        if !was_linked && self.fc.heartbeat_ms.is_some() {
            self.out.target = (self.fc.sysid, self.fc.compid);
            self.params.set_target(
                self.fc.sysid,
                self.fc.compid,
                self.fc.firmware() == Some(Fw::Px4),
            );
        }
        self.params.on_msg(msg, now);
        let Some(adapter) = self.adapter() else {
            return;
        };
        if let Some(run) = self.run.as_mut() {
            let ground_done = self.state.ground.state == WizardState::Done;
            let Engine {
                fc,
                params,
                out,
                state,
                inputs,
                snapshot_body,
                ..
            } = self;
            let mut cx = Cx {
                now,
                wizard: run.wizard,
                fc,
                params,
                out,
                data: &mut state.data,
                adapter,
                inputs,
                ground_done,
                snapshot: snapshot_body.as_deref(),
            };
            if let Some(s) = run.steps.get_mut(run.idx) {
                s.on_msg(msg, &mut cx);
            }
        }
    }

    /// A raw AUTOPILOT_VERSION frame: its `uid2` (the decoded message lacks it).
    pub fn on_version_frame(&mut self, frame: &[u8]) {
        if let Some(u2) = fcstate::uid2_from_frame(frame) {
            self.fc.uid2 = Some(u2);
        }
    }

    /// File the setup state under the aircraft identity once AUTOPILOT_VERSION
    /// has settled (its raw `uid2` frame comes on a separate channel). The
    /// first identity sticks for the session. Temporary parameter values a
    /// run left on this FC go back from here on, armed or not.
    fn adopt_identity(&mut self, now: u64) {
        if self.uid.is_some() {
            return;
        }
        if self
            .fc
            .version_ms
            .is_none_or(|t| now.saturating_sub(t) < IDENTITY_SETTLE_MS)
        {
            return;
        }
        let Some((uid, source)) = self.fc.identity() else {
            return;
        };
        self.state = self.store.load(&uid);
        self.state.uid_source = Some(source);
        self.params.load_journal(&self.state.put_back);
        self.mark_interrupted();
        self.snapshot_body = self
            .state
            .data
            .snapshot
            .as_deref()
            .and_then(|n| self.store.read_snapshot(&uid, n));
        if source == IdSource::Derived {
            tracing::info!(uid = %uid, "fc_setup_identity_derived");
        }
        self.uid = Some(uid);
        self.uid_source = Some(source);
        self.wizard_dirty = true;
    }

    /// Pilot-side inputs for the next tick.
    pub fn set_inputs(&mut self, inputs: PilotInputs) {
        self.inputs = inputs;
    }

    /// The pilot's current owner is (or is not) `tuning`.
    pub fn set_pilot_tuning(&mut self, tuning: bool) {
        self.pilot_tuning = tuning;
    }

    /// Result of an [`Effect::EnterTuning`].
    pub fn tuning_result(&mut self, ok: bool, now: u64) {
        if ok {
            self.tuning = Tuning::Held;
            self.pilot_tuning = true;
        } else {
            self.tuning = Tuning::None;
            self.fail_current("setup.blocker.tuning_refused", now);
        }
    }

    // ---------------------------------------------------------------- requests

    pub fn wizard_state(&self, w: WizardId) -> WizardState {
        match w {
            WizardId::Ground => self.state.ground.state,
            WizardId::Air => self.state.air.state,
        }
    }

    pub fn data(&self) -> &WizardData {
        &self.state.data
    }

    /// The FC identity, its stored airframe record and the wizard's
    /// propeller size, once the identity is known.
    pub fn airframe(&self) -> Option<(&str, Option<&crate::airframe::Record>, Option<f32>)> {
        Some((
            self.uid.as_deref()?,
            self.state.data.airframe.as_ref(),
            self.state.data.prop_in,
        ))
    }

    /// File the pilot's airframe record for the FC `uid` in its state;
    /// ignored for any other FC.
    pub fn set_airframe(&mut self, uid: &str, record: crate::airframe::Record, now: u64) {
        if self.uid.as_deref() != Some(uid) {
            return;
        }
        crate::airframe::log_record("pilot_airframe_saved", uid, &record);
        self.state.data.airframe = Some(record);
        self.persist(now);
    }
}
