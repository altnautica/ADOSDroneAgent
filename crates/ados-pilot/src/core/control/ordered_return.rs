//! The return the pilot orders from the FC: SmartRTL along the flown path,
//! landing in place when the FC cannot fly one. A member of a swarm returns at
//! its own height instead, so aircraft sent home together cross apart: the
//! pilot climbs it there in GUIDED, inside every limit any owner flies in, and
//! the FC then flies its RTL, which holds that height to home. A climb that
//! something overhead stops, or that the FC does not fly, falls back to the
//! SmartRTL.

use ados_protocol::flight_modes::{return_mode, MODE_CONFIRM_MS};
use ados_protocol::pilot::{Owner, VehicleClass};

use super::{max_abs, PREEMPT_AXIS};
use crate::core::{Pilot, SwarmGoal};
use crate::flows::banner;
use crate::modes::copter;

/// This near its height the climb is done, m.
const REACHED_M: f32 = 0.5;
/// A climb counts as going on while it gains this much, m, ...
const GAIN_M: f32 = 0.3;
/// ... at least this often, ms: long enough for an aircraft over it to clear.
const STALL_MS: u64 = 8_000;
/// The FC has this long to enter GUIDED for the climb, ms.
const GUIDED_MS: u64 = 2 * MODE_CONFIRM_MS;

/// A return mode commanded, not yet flying.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReturnReq {
    pub at_ms: u64,
    /// The FC mode it was asked from.
    pub asked_in: u32,
    pub mode: u32,
}

/// The climb to the slot's return height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerClimb {
    /// Above home, m.
    to_m: f32,
    since_ms: u64,
    /// The highest so far, m above home, and when.
    best: (f32, u64),
}

impl Pilot {
    /// The return, for `reason`.
    pub(in crate::core) fn command_return(&mut self, reason: &str, now_ms: u64) {
        self.end_supervision();
        self.sup.return_battery_pct = None;
        match self.layer(now_ms) {
            Some((to_m, h)) if h < to_m - REACHED_M => self.climb_to(to_m, h, reason, now_ms),
            Some(_) => self.order_return(copter::RTL, reason, now_ms),
            None => {
                let mode = return_mode(self.fc.vehicle_class()).mode;
                self.order_return(mode, reason, now_ms);
            }
        }
    }

    /// The height above home this vehicle returns at and the one it has now,
    /// where the pilot can fly it there.
    fn layer(&self, now_ms: u64) -> Option<(f32, f32)> {
        let to_m = self.return_layer_m()?;
        let h = self.fc.ekf_height(now_ms)?;
        (self.fc.home_local.is_some() && self.position_unverified(now_ms).is_none())
            .then_some((to_m, h))
    }

    /// The mode a held return goes on in.
    pub(super) fn resumed_return(&self, now_ms: u64) -> u32 {
        match self.layer(now_ms) {
            Some((to_m, h)) if h >= to_m - 2.0 * REACHED_M => copter::RTL,
            _ => copter::SMART_RTL,
        }
    }

    /// The FC flies the return in `mode`; a copter's is watched until it does.
    fn order_return(&mut self, mode: u32, reason: &str, now_ms: u64) {
        let asked_in = self.fc.custom_mode;
        self.set_mode(mode, now_ms);
        if self.fc.vehicle_class() == VehicleClass::Multirotor {
            self.sup.return_req = Some(ReturnReq {
                at_ms: now_ms,
                asked_in,
                mode,
            });
        }
        self.set_owner(Owner::FcMode, "rth");
        let mode = self.family().mode_name(mode);
        tracing::info!(target: "ados_pilot", %mode, reason, "pilot_return");
    }

    fn climb_to(&mut self, to_m: f32, from_m: f32, reason: &str, now_ms: u64) {
        if !self.in_guided() {
            let g = self.family().guided();
            self.set_mode(g, now_ms);
        }
        self.set_owner(Owner::Pilot, "rth");
        self.goto = None;
        self.swarm = None;
        self.engage_pilot(now_ms);
        // Sticks held over from before never end the return: centred first.
        self.sessions.arm_gate();
        self.sup.climb = Some(LayerClimb {
            to_m,
            since_ms: now_ms,
            best: (from_m, now_ms),
        });
        tracing::info!(target: "ados_pilot", mode = "climb", from_m, to_m, reason, "pilot_return");
    }

    /// Every tick: hand the climb over once it is done or cannot go on, and
    /// to the operator who moves the sticks.
    pub(super) fn watch_climb(&mut self, now_ms: u64) {
        let Some(mut c) = self.sup.climb else {
            return;
        };
        if !self.fc.armed || self.fc.landed() || self.owner() != Owner::Pilot {
            self.sup.climb = None;
            return;
        }
        if max_abs(self.stick_axes()) > PREEMPT_AXIS {
            self.note_operator_took(now_ms);
            self.engage_pilot(now_ms);
            self.sessions.arm_gate();
            self.drop_return();
            self.banner = Some(banner("pilot.banner.pilot_took_control", &[], now_ms));
            return;
        }
        let h = self.fc.ekf_height(now_ms).unwrap_or(f32::NEG_INFINITY);
        if h > c.best.0 + GAIN_M {
            c.best = (h, now_ms);
        }
        self.sup.climb = Some(c);
        // The operator's ceiling is over the ground: on a rise it comes first.
        let ceiling = self.settings.pilot.max_alt() - REACHED_M;
        let at_ceiling = self.agl(now_ms).is_some_and(|a| a >= ceiling);
        let late = !self.in_guided() && now_ms.saturating_sub(c.since_ms) >= GUIDED_MS;
        if h >= c.to_m - REACHED_M || at_ceiling {
            self.order_return(copter::RTL, "climbed", now_ms);
        } else if late || now_ms.saturating_sub(c.best.1) >= STALL_MS {
            self.order_return(copter::SMART_RTL, "climb_blocked", now_ms);
        }
    }

    /// This tick's command of the climb.
    pub(super) fn fly_climb(&mut self, dt: f32, now_ms: u64) {
        let up = self.limits_now(now_ms).v_up;
        let g = SwarmGoal {
            vel: [0.0, 0.0, -up],
            yaw: None,
            at_ms: now_ms,
        };
        self.fly_swarm(g, dt, now_ms);
    }

    /// The pilot itself flies the vehicle home, or up on its way: no failsafe
    /// starts the return again and no skill takes the vehicle from it.
    pub(super) fn flies_home(&self) -> bool {
        self.sup.routed.is_some() || self.sup.climb.is_some()
    }

    /// Drop a pending return request (an operator action took over).
    pub(in crate::core) fn drop_return(&mut self) {
        self.sup.return_req = None;
        self.sup.return_battery_pct = None;
    }

    /// The FC refused a mode command (a failed COMMAND_ACK).
    pub(in crate::core) fn mode_refused(&mut self, now_ms: u64) {
        let req = self.sup.return_req;
        if let Some(r) = req.filter(|r| self.fc.custom_mode != r.mode) {
            self.return_refused(r, "refused", now_ms);
        }
    }

    /// The FC does not fly the return asked for: an RTL gives way to the
    /// SmartRTL, that to a landing in place.
    fn return_refused(&mut self, r: ReturnReq, why: &str, now_ms: u64) {
        if r.mode == copter::RTL {
            self.order_return(copter::SMART_RTL, why, now_ms);
        } else {
            self.return_fallback(why, now_ms);
        }
    }

    /// A commanded return: the FC flying it ends the request (a low-battery
    /// return is announced then); the FC still in the mode it was asked from
    /// [`MODE_CONFIRM_MS`] later did not take it; any other mode is someone
    /// else's (an operator, an FC failsafe) and is never overridden.
    pub(super) fn check_return(&mut self, now_ms: u64) {
        let Some(r) = self.sup.return_req else {
            return;
        };
        if !self.fc.armed || self.fc.landed() {
            self.drop_return();
            return;
        }
        let mode = self.fc.custom_mode;
        if mode == r.mode {
            self.sup.return_req = None;
            if let Some(pct) = self.sup.return_battery_pct.take() {
                let (taken, key) = if mode == copter::SMART_RTL {
                    ("smart_rtl", "pilot.banner.low_battery_smart_rtl")
                } else {
                    ("rtl", "pilot.banner.low_battery_returning")
                };
                tracing::warn!(target: "ados_pilot", pct, action = "rth", taken, "pilot_low_battery_action");
                self.announce_low_battery("rth", key, pct, now_ms);
            }
        } else if mode != r.asked_in {
            tracing::info!(target: "ados_pilot", mode, reason = "superseded", "pilot_return");
            self.drop_return();
        } else if now_ms.saturating_sub(r.at_ms) >= MODE_CONFIRM_MS {
            self.return_refused(r, "no_mode_change", now_ms);
        }
    }
}
