//! How the setup engine talks to the pilot core.

use tokio::sync::{mpsc, oneshot, watch};

use super::SetupView;
use crate::liftoff::Stop;

/// Commands from the setup engine to the core.
pub enum CoreCmd {
    EnterTuning(oneshot::Sender<bool>),
    ExitTuning,
    SetControlMode(ados_protocol::pilot::ControlMode),
    SetRcAdosPosition(u8),
    /// Declare `pilot.rc_receiver` through the pilot's `rc_receiver` action.
    SetRcReceiver(ados_protocol::pilot::RcReceiver),
    /// `Some(need)`: setup incomplete (blocks arming); `None`: complete.
    SetupNeeded(Option<crate::setup::SetupNeed>),
    /// The setup engine's active step id, `None` without a run.
    SetupStep(Option<&'static str>),
    /// The setup-strings key of the air wizard's last non-operator abort
    /// while it is shown, `None` otherwise.
    SetupAbort(Option<String>),
    /// The setup engine is about to ask the FC for this custom mode.
    SetupMode(u32),
    /// The setup engine's take-off is on the ground with the motors running:
    /// an operator's stop is the engine's to carry out.
    SetupLift(bool),
    /// What a setup take-off's supervised lift-off found.
    LiftoffOutcome(crate::airframe::LiftoffOutcome),
    /// The FC identity is known: its stored airframe record and the
    /// wizard's propeller size.
    AirframeLoad {
        uid: String,
        record: Option<crate::airframe::Record>,
        prop_in: Option<f32>,
    },
}

/// Handle the setup engine uses to take and give back the `tuning` owner.
#[derive(Clone)]
pub struct PilotHandle {
    pub cmd: mpsc::Sender<CoreCmd>,
    /// Operator sticks while the owner is `tuning`.
    pub tuning_axes: watch::Receiver<[f32; 4]>,
    /// The current owner (an operator action ending `tuning` shows here).
    pub owner: watch::Receiver<ados_protocol::pilot::Owner>,
    /// The stop asked of the setup engine's take-off while it is on the
    /// ground ([`CoreCmd::SetupLift`]).
    pub lift_stop: watch::Receiver<Option<Stop>>,
    /// Readiness and link state, refreshed at the 10 Hz state publish.
    pub status: watch::Receiver<SetupView>,
}

impl PilotHandle {
    pub async fn enter_tuning(&self) -> bool {
        let (tx, rx) = oneshot::channel();
        if self.cmd.send(CoreCmd::EnterTuning(tx)).await.is_err() {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn exit_tuning(&self) {
        let _ = self.cmd.send(CoreCmd::ExitTuning).await;
    }

    pub async fn set_control_mode(&self, mode: ados_protocol::pilot::ControlMode) {
        let _ = self.cmd.send(CoreCmd::SetControlMode(mode)).await;
    }

    pub async fn set_rc_ados_position(&self, slot: u8) {
        let _ = self.cmd.send(CoreCmd::SetRcAdosPosition(slot)).await;
    }

    pub async fn set_rc_receiver(&self, rc: ados_protocol::pilot::RcReceiver) {
        let _ = self.cmd.send(CoreCmd::SetRcReceiver(rc)).await;
    }

    pub async fn setup_needed(&self, msg: Option<crate::setup::SetupNeed>) {
        let _ = self.cmd.send(CoreCmd::SetupNeeded(msg)).await;
    }

    pub async fn setup_step(&self, step: Option<&'static str>) {
        let _ = self.cmd.send(CoreCmd::SetupStep(step)).await;
    }

    pub async fn setup_abort(&self, key: Option<String>) {
        let _ = self.cmd.send(CoreCmd::SetupAbort(key)).await;
    }

    /// The setup engine's take-off is (or no longer is) on the ground.
    pub async fn setup_lift(&self, on_ground: bool) {
        let _ = self.cmd.send(CoreCmd::SetupLift(on_ground)).await;
    }

    /// Note a mode the setup engine commands, before its DO_SET_MODE goes
    /// out, so the FC's change to it reads as the operator's, not a failsafe.
    pub async fn setup_mode(&self, mode: u32) {
        let _ = self.cmd.send(CoreCmd::SetupMode(mode)).await;
    }

    /// Hand a setup lift-off's outcome to airframe health.
    pub async fn liftoff_outcome(&self, o: crate::airframe::LiftoffOutcome) {
        let _ = self.cmd.send(CoreCmd::LiftoffOutcome(o)).await;
    }

    /// Hand the FC identity's stored airframe record to airframe health.
    pub async fn airframe_load(
        &self,
        uid: String,
        record: Option<crate::airframe::Record>,
        prop_in: Option<f32>,
    ) {
        let _ = self
            .cmd
            .send(CoreCmd::AirframeLoad {
                uid,
                record,
                prop_in,
            })
            .await;
    }
}
