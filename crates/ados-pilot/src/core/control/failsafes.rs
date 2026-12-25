//! The pilot's own failsafes in the control tick: a lost controller, link
//! loss and the low-battery countdown (the return, or Land on a multirotor
//! that lands on a low battery: [`crate::batt_failsafe::lands_on_low`]),
//! announced and logged.
//!
//! [`Failsafes`] holds their state and decides from plain inputs, with no
//! FC, world or I/O; the pilot gathers the inputs, applies the verdicts and
//! owns the announcements.

use super::super::Pilot;
use super::energy::Energy;
use crate::failsafe::Failsafe;

mod battery;
mod link;
#[cfg(test)]
mod tests;

#[cfg(test)]
use battery::{Battery, BatteryStep};
#[cfg(test)]
use link::Inputs;

/// What a failsafe does to the vehicle; the pilot applies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum FailsafeAction {
    /// Return home, for the reason named (`link_loss`, `low_battery`).
    Rth(&'static str),
    Land,
    /// Revoke any lease and brake to a hold.
    Hold,
}

/// The pilot's failsafe state: the operator link and heartbeat timers, the
/// controller-lost latch, the low-battery countdown and the energy estimate
/// behind it.
#[derive(Debug, Default)]
pub(in crate::core) struct Failsafes {
    /// Controller staleness, surface link loss and the pilot heartbeat.
    pub timers: Failsafe,
    /// The low-battery countdown's deadline while it runs.
    pub rth_deadline_ms: Option<u64>,
    /// The operator cancelled the countdown (or it fired): none starts again
    /// until the charge recovers 5 % above the need.
    pub low_batt_cancelled: bool,
    /// The low-battery action counting down or taken (`land` / `rth`),
    /// published as `low_battery_action`.
    pub low_batt_action: Option<&'static str>,
    /// The operator was told the charge is unknown; cleared by the next
    /// level the FC reports.
    battery_lost: bool,
    /// The controller-lost hold was taken; cleared by the next input.
    controller_lost_shown: bool,
    /// The current average the low-battery return's energy estimate uses.
    pub energy: Energy,
}

impl Failsafes {
    /// An input frame from the owning session: its sticks are alive.
    pub fn on_input(&mut self, now_ms: u64) {
        self.timers.on_input(now_ms);
        self.controller_lost_shown = false;
    }

    /// Disarmed: the link timers and the low-battery countdown start over.
    pub fn on_disarmed(&mut self) {
        self.timers.reset_link();
        self.rth_deadline_ms = None;
        self.low_batt_cancelled = false;
        self.low_batt_action = None;
        self.battery_lost = false;
    }
}

impl Pilot {
    /// Take a failsafe's action; `Err` names why the FC refused it.
    fn apply_failsafe(&mut self, action: FailsafeAction, now_ms: u64) -> Result<(), String> {
        match action {
            FailsafeAction::Rth(reason) => self.do_rth(reason, now_ms),
            FailsafeAction::Land => self.do_land(now_ms),
            FailsafeAction::Hold => {
                self.revoke("link-loss");
                self.brake_hold(Some("link-loss"));
                Ok(())
            }
        }
    }
}
