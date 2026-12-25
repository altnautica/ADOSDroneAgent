//! The failsafe for a pilot that died while it flew the vehicle: which FC mode
//! to command, resent until something shows it is no longer needed.

use ados_protocol::flight_modes::{
    guided_mode, hold_mode, land_mode, return_mode, ModeOrder, MAV_AUTOPILOT_ARDUPILOT,
    MODE_CONFIRM_MS,
};
use ados_protocol::pilot::VehicleClass;

use super::DEATH_MS;
use crate::state::VehicleState;

/// How often the mode is sent again while the vehicle is not in it.
pub const RESEND_MS: u64 = 500;

/// `pilot.link_loss_action`: what the vehicle does when the pilot is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LossAction {
    #[default]
    Rth,
    Hold,
    Land,
}

impl LossAction {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rth" => Some(Self::Rth),
            "hold" => Some(Self::Hold),
            "land" => Some(Self::Land),
            _ => None,
        }
    }

    fn order(self, class: VehicleClass) -> ModeOrder {
        match self {
            Self::Rth => return_mode(class),
            Self::Hold => hold_mode(class),
            Self::Land => land_mode(class),
        }
    }
}

/// What the flight controller's last HEARTBEAT said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeartbeatView {
    pub autopilot: i64,
    pub armed: bool,
    pub custom_mode: u32,
    pub age_ms: u64,
}

impl HeartbeatView {
    /// `None` until a HEARTBEAT arrived.
    pub fn of(st: &VehicleState) -> Option<Self> {
        Some(Self {
            autopilot: st.autopilot,
            armed: st.armed,
            custom_mode: st.custom_mode as u32,
            age_ms: st.clock.since(st.heartbeat_at?).as_millis() as u64,
        })
    }
}

/// The mode being commanded for one silence of the pilot.
#[derive(Debug)]
struct Loss {
    order: ModeOrder,
    /// The mode sent now: the order's, or its fallback.
    command: u32,
    sent_ms: u64,
    /// When a command first left for the FC; the fallback counts from it.
    delivered_ms: Option<u64>,
}

/// Follows the pilot's state and the FC's mode, and decides what to command
/// when the state stops.
#[derive(Debug, Default)]
pub(super) struct DeathWatch {
    /// The class of the vehicle the pilot flies, `None` while it flies nothing
    /// (not in `ados`, disarmed, landed, or the FC owns motion).
    flying: Option<VehicleClass>,
    /// A pilot state arrived since the last check.
    state_seen: bool,
    /// The FC's mode while the pilot was last heard.
    flown_in: Option<u32>,
    /// Nothing more to command for this silence.
    settled: bool,
    loss: Option<Loss>,
}

impl DeathWatch {
    /// The pilot is alive.
    pub(super) fn pilot_heard(&mut self) {
        self.state_seen = true;
        self.settled = false;
        self.loss = None;
    }

    /// What the pilot says it flies.
    pub(super) fn set_flying(&mut self, class: Option<VehicleClass>) {
        self.flying = class;
    }

    /// A client commanded a mode: the vehicle is the operator's.
    pub(super) fn client_mode(&mut self) {
        self.settle("client_mode");
    }

    /// The last command was written to the FC.
    pub(super) fn delivered(&mut self) {
        if let Some(l) = &mut self.loss {
            l.delivered_ms.get_or_insert(l.sent_ms);
        }
    }

    /// The mode to send now, `silent_ms` after the pilot's last state.
    ///
    /// It is sent at once and every [`RESEND_MS`] until the FC shows it, the
    /// pilot returns, the vehicle disarms, or someone else changes the mode: a
    /// client, an RC switch or an FC failsafe, which are never overridden. A
    /// change to GUIDED is the dead pilot's own last request, not someone
    /// else's. `action` is read once per silence.
    pub(super) fn check(
        &mut self,
        now_ms: u64,
        silent_ms: u64,
        fc: HeartbeatView,
        action: impl FnOnce() -> LossAction,
    ) -> Option<u32> {
        if std::mem::take(&mut self.state_seen) {
            self.flown_in = Some(fc.custom_mode);
        }
        let class = self.flying?;
        // The mode numbers are ArduPilot's; any other firmware flies its own
        // offboard-loss action.
        if silent_ms < DEATH_MS || self.settled || fc.autopilot != MAV_AUTOPILOT_ARDUPILOT {
            return None;
        }
        if !fc.armed {
            self.settle("disarmed");
            return None;
        }
        let order = self
            .loss
            .as_ref()
            .map_or_else(|| action().order(class), |l| l.order);
        if fc.custom_mode == order.mode || Some(fc.custom_mode) == order.fallback {
            self.settle("entered");
            return None;
        }
        if Some(fc.custom_mode) != self.flown_in && fc.custom_mode != guided_mode(class) {
            self.settle("superseded");
            return None;
        }
        let Some(loss) = &mut self.loss else {
            tracing::warn!(custom_mode = order.mode, "pilot_death_failsafe");
            self.loss = Some(Loss {
                order,
                command: order.mode,
                sent_ms: now_ms,
                delivered_ms: None,
            });
            return Some(order.mode);
        };
        if let (Some(fallback), Some(t)) = (order.fallback, loss.delivered_ms) {
            // Only a heartbeat from after the FC had the command says the
            // mode was not entered.
            let heard_ms = now_ms.saturating_sub(fc.age_ms);
            if loss.command != fallback
                && now_ms.saturating_sub(t) >= MODE_CONFIRM_MS
                && heard_ms >= t + RESEND_MS
            {
                tracing::warn!(custom_mode = fallback, "pilot_death_failsafe_fallback");
                loss.command = fallback;
                loss.sent_ms = now_ms;
                return Some(fallback);
            }
        }
        if now_ms.saturating_sub(loss.sent_ms) < RESEND_MS {
            return None;
        }
        loss.sent_ms = now_ms;
        Some(loss.command)
    }

    fn settle(&mut self, reason: &'static str) {
        self.settled = true;
        if self.loss.take().is_some() {
            tracing::info!(reason, "pilot_death_failsafe_done");
        }
    }
}
