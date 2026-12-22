//! The controller-lost hold and the link-loss action.

use ados_protocol::pilot::Owner;
use serde_json::json;

use super::{FailsafeAction, Failsafes};
use crate::config::LinkLossAction;
use crate::core::Pilot;
use crate::flows::banner;

/// What the controller and link-loss failsafes read this tick.
#[derive(Debug, Clone, Copy)]
pub(in crate::core) struct Inputs {
    pub owner: Owner,
    /// An operator stick session owns the sticks.
    pub session: bool,
    /// Armed and not landed by the FC's own landed state.
    pub airborne: bool,
    /// An RC transmitter is declared (`pilot.rc_receiver`).
    pub rc_present: bool,
    /// The pilot routes a blocked return home itself.
    pub routed: bool,
    /// The pilot lands the vehicle.
    pub landing: bool,
    /// [`Pilot::fc_returns_or_lands`].
    pub fc_returns_or_lands: bool,
    /// `pilot.link_loss_s`, ms.
    pub link_window_ms: u64,
    pub link_loss_action: LinkLossAction,
}

impl Failsafes {
    /// Controller lost: the owning session stopped streaming while the
    /// pilot flies its sticks. True once per loss.
    pub fn controller_lost(&mut self, now_ms: u64, i: &Inputs) -> bool {
        if i.owner == Owner::Pilot
            && i.session
            && self.timers.input_stale(now_ms)
            && !self.controller_lost_shown
        {
            self.controller_lost_shown = true;
            return true;
        }
        false
    }

    /// The link-loss failsafe: the configured action once the operator link
    /// has been silent for the window.
    pub fn tick(&mut self, now_ms: u64, i: &Inputs) -> Option<FailsafeAction> {
        let window = i.link_window_ms;
        let lost = if i.rc_present {
            let flying = matches!(
                i.owner,
                Owner::Pilot | Owner::Skill | Owner::Goto | Owner::Swarm
            );
            i.airborne && flying && !i.routed && self.timers.link_lost(now_ms, window)
        } else {
            // No RC transmitter: every airborne owner, each operator
            // instance on its own, except while the FC returns or lands or
            // the pilot lands.
            i.airborne
                && !i.landing
                && !i.fc_returns_or_lands
                && self.timers.instances.lost(now_ms, window).is_some()
        };
        lost.then_some(match i.link_loss_action {
            LinkLossAction::Rth => FailsafeAction::Rth("link_loss"),
            LinkLossAction::Land => FailsafeAction::Land,
            LinkLossAction::Hold => FailsafeAction::Hold,
        })
    }
}

impl Pilot {
    /// The failsafe inputs this tick.
    fn failsafe_inputs(&self) -> Inputs {
        Inputs {
            owner: self.owner(),
            session: self.sessions.owner.is_some(),
            // The FC's own landed state: a touchdown never holds a failsafe back.
            airborne: self.fc.armed && !self.fc.landed(),
            rc_present: self.settings.pilot.rc_receiver.is_present(),
            routed: self.sup.routed.is_some(),
            landing: self.landing,
            fc_returns_or_lands: self.fc_returns_or_lands(),
            link_window_ms: u64::from(self.settings.pilot.link_loss_s) * 1000,
            link_loss_action: self.settings.pilot.link_loss_action,
        }
    }

    pub(in crate::core::control) fn failsafes(&mut self, now_ms: u64) {
        self.watch_rc(now_ms);
        let inputs = self.failsafe_inputs();
        // Controller lost: the sticks ask nothing, so the reference brakes
        // to a hold on the profile's brake limits, and resumed frames fly
        // only once centred.
        if self.fs.controller_lost(now_ms, &inputs) {
            self.sessions.axes = [0.0; 4];
            self.sessions.arm_gate();
            self.brake_hold(Some("controller-lost"));
            self.banner = Some(banner("pilot.banner.controller_lost", &[], now_ms));
        }
        if let Some(action) = self.fs.tick(now_ms, &inputs) {
            self.link_loss_action(action, now_ms);
        }
    }

    /// The FC flies a failsafe of its own, or a return or a landing, or the
    /// pilot routes a blocked return home: with no RC transmitter, link loss
    /// leaves it alone (a critical-battery Land is never turned into a
    /// return), and no skill takes the vehicle back from it.
    pub(in crate::core) fn fc_returns_or_lands(&self) -> bool {
        let fam = self.family();
        let mode = self.fc.custom_mode;
        self.fc_failsafe || fam.is_rtl(mode) || fam.is_land(mode) || self.sup.routed.is_some()
    }

    fn link_loss_action(&mut self, action: FailsafeAction, now_ms: u64) {
        self.banner = Some(banner(
            "pilot.banner.link_loss",
            &[
                (
                    "action",
                    json!(self.settings.pilot.link_loss_action.as_str()),
                ),
                ("in_s", json!(0)),
            ],
            now_ms,
        ));
        // A tuning flight ends first, as for the operator's own safety
        // actions.
        if self.owner() == Owner::Tuning {
            self.exit_tuning(now_ms);
        }
        let _ = self.apply_failsafe(action, now_ms);
    }
}
