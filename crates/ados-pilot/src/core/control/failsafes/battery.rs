//! The low-battery failsafe: the countdown to a return, or to a landing on a
//! multirotor that lands on a low battery
//! ([`crate::batt_failsafe::lands_on_low`]).

use ados_protocol::pilot::{Owner, VehicleClass};
use serde_json::json;

use super::super::energy::Reserve;
use super::{FailsafeAction, Failsafes};
use crate::core::Pilot;
use crate::flows::banner;

/// MAVLink severity of the low-battery announcement: CRITICAL.
const LOW_BATT_SEVERITY: u8 = 2;
/// ... and of an unknown charge: WARNING.
const UNKNOWN_SEVERITY: u8 = 4;

/// The banners a low-battery countdown shows.
const COUNTDOWN_BANNERS: [&str; 3] = [
    "pilot.banner.low_battery_land_in",
    "pilot.banner.low_battery_rth_energy",
    "pilot.banner.low_battery_rth",
];

/// What the low-battery failsafe reads this tick.
#[derive(Debug, Clone, Copy)]
pub(in crate::core) struct Battery {
    /// The FC's charge level, %.
    pub pct: f32,
    /// The FC's low level, %, or the reserve floor.
    pub low_pct: f32,
    pub airborne: bool,
    /// The low-battery action lands where it is instead of returning.
    pub land: bool,
    /// The reserve for the way home from here, while airborne.
    pub reserve: Option<Reserve>,
    /// The FC flies a mode of its own, or the pilot routes a blocked
    /// return: no countdown starts or fires.
    pub held_off: bool,
    /// `pilot.low_battery_countdown_s`.
    pub countdown_s: u32,
}

/// Why the low-battery failsafe acts: the need and where it came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::core) struct Need {
    /// The charge the way home needs, %.
    pub need_pct: f32,
    /// `energy` (the estimate) or `floor`.
    pub basis: &'static str,
    /// The time home the need counts, s.
    pub return_s: f32,
    /// `land` or `rth`.
    pub action: &'static str,
}

/// A low-battery verdict for the pilot to announce or apply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::core) enum BatteryStep {
    /// A countdown started: its banner key and length.
    Countdown {
        key: &'static str,
        in_s: u32,
        need: Need,
    },
    /// The charge covers the way home again: the countdown stopped.
    Withdrawn { need_pct: f32 },
    /// The countdown ran out: take the action.
    Fire { action: FailsafeAction, need: Need },
}

impl Failsafes {
    /// No charge level from the FC: no reserve.
    pub fn no_battery(&mut self) {
        self.energy.reserve = None;
    }

    /// The low-battery countdown: started when the charge falls to the need
    /// (or the floor), withdrawn when it covers the way home again, fired
    /// when it runs out.
    pub fn battery(&mut self, now_ms: u64, b: &Battery) -> Option<BatteryStep> {
        if !b.airborne {
            self.energy.clear();
        }
        self.energy.reserve = b.reserve;
        let short = b.reserve.is_some_and(|r| r.short);
        // Re-armed 5 % above the level it fired at (the need shrinks on the
        // way home).
        let need_pct = b.reserve.map_or(b.low_pct, |r| r.need_pct);
        let rearm_pct = self.energy.latch_pct.unwrap_or(need_pct).max(need_pct) + 5.0;
        if !b.airborne || (b.pct > rearm_pct && !short) {
            self.rth_deadline_ms = None;
            self.low_batt_action = None;
            self.energy.latch_pct = None;
            if b.pct > rearm_pct {
                self.low_batt_cancelled = false;
            }
            return None;
        }
        // A running countdown either ends in the return or is withdrawn: once
        // the charge is 5 % above the need again (the path home was pruned
        // as a survey crossed its own lanes, or the vehicle came closer), it
        // stops, and a later shortfall starts a fresh one. It used to freeze
        // with its deadline set, still publishing the countdown, and the
        // next shortfall fired the return at once with no countdown.
        let counting = self.rth_deadline_ms.is_some();
        if counting && !self.low_batt_cancelled && !short && b.pct > need_pct + 5.0 {
            self.rth_deadline_ms = None;
            self.low_batt_action = None;
            self.energy.latch_pct = None;
            return Some(BatteryStep::Withdrawn { need_pct });
        }
        if (!counting && b.pct > b.low_pct && !short) || self.low_batt_cancelled || b.held_off {
            return None;
        }
        // Above the floor only the energy estimate starts a countdown.
        let basis = if b.pct > b.low_pct { "energy" } else { "floor" };
        let action = if b.land { "land" } else { "rth" };
        let need = Need {
            need_pct,
            basis,
            return_s: b.reserve.map_or(0.0, |r| r.return_s),
            action,
        };
        self.low_batt_action = Some(action);
        let Some(deadline) = self.rth_deadline_ms else {
            self.energy.latch_pct = Some(need_pct);
            self.rth_deadline_ms = Some(now_ms + u64::from(b.countdown_s) * 1000);
            // The countdown names the action it ends in, and a return the
            // energy estimate asked for names the charge the way home needs.
            let key = match (b.land, basis) {
                (true, _) => "pilot.banner.low_battery_land_in",
                (false, "energy") => "pilot.banner.low_battery_rth_energy",
                (false, _) => "pilot.banner.low_battery_rth",
            };
            return Some(BatteryStep::Countdown {
                key,
                in_s: b.countdown_s,
                need,
            });
        };
        if now_ms < deadline {
            return None;
        }
        self.rth_deadline_ms = None;
        self.low_batt_cancelled = true;
        let action = if b.land {
            FailsafeAction::Land
        } else {
            FailsafeAction::Rth("low_battery")
        };
        Some(BatteryStep::Fire { action, need })
    }

    /// The operator stopped the countdown (Cancel, Pause). True when one was
    /// running.
    pub fn cancel(&mut self) -> bool {
        self.low_batt_action = None;
        self.rth_deadline_ms.take().is_some()
    }
}

impl Pilot {
    /// The charge the low-battery failsafe acts at, %: the FC's low level, or
    /// the reserve floor (`CAPACITY_RESERVE`) when it has none.
    pub(in crate::core) fn battery_low_pct(&self) -> f32 {
        let p = &self.fc.params;
        match (p.get("BATT_LOW_MAH"), p.get("BATT_CAPACITY")) {
            (Some(&l), Some(&c)) if l > 0.0 && c > 0.0 => l / c * 100.0,
            _ => crate::batt_failsafe::CAPACITY_RESERVE[0].1 * 100.0,
        }
    }

    pub(in crate::core::control) fn low_battery(&mut self, now_ms: u64) {
        let known = self.fc.battery(now_ms);
        // A countdown already running still ends in its action: the last
        // charge heard was low.
        let counting = self.fs.rth_deadline_ms.is_some();
        let last = self.fc.battery_pct.map(|s| s.v).filter(|_| counting);
        let Some(pct) = known.or(last) else {
            self.fs.no_battery();
            self.battery_lost(now_ms);
            return;
        };
        if known.is_some() {
            self.fs.battery_lost = false;
        }
        let low_pct = self.battery_low_pct();
        let airborne = self.fc.armed && !self.fc.landed();
        // A multirotor that may fly without GNSS lands where it is: a return
        // climbs to the RTL altitude, into the roof indoors. In a confined
        // place on external nav it returns along the flown path instead (the
        // `battery_failsafe` readiness item's rule).
        let land = self.fc.vehicle_class() == VehicleClass::Multirotor
            && crate::batt_failsafe::lands_on_low(self.settings.pilot.place_class, |n| {
                self.fc.params.get(n).copied()
            });
        let reserve = airborne.then(|| {
            let r = self.battery_reserve(pct, low_pct, now_ms);
            // Landing where it is needs no charge for the way home.
            if land {
                Reserve {
                    need_pct: low_pct,
                    energy: false,
                    short: false,
                    ..r
                }
            } else {
                r
            }
        });
        let b = Battery {
            pct,
            low_pct,
            airborne,
            land,
            reserve,
            held_off: matches!(self.owner(), Owner::FcMode) || self.flies_home(),
            countdown_s: self.settings.pilot.low_battery_countdown_s,
        };
        match self.fs.battery(now_ms, &b) {
            None => {}
            Some(BatteryStep::Withdrawn { need_pct }) => {
                self.withdraw_low_battery(pct, need_pct, now_ms);
            }
            Some(BatteryStep::Countdown { key, in_s, need }) => {
                self.banner = Some(banner(
                    key,
                    &[
                        ("pct", json!(whole_pct(pct))),
                        ("need_pct", json!(whole_pct(need.need_pct))),
                        ("in_s", json!(in_s)),
                    ],
                    now_ms,
                ));
                tracing::warn!(
                    target: "ados_pilot",
                    pct,
                    need_pct = need.need_pct,
                    basis = need.basis,
                    return_s = need.return_s,
                    action = need.action,
                    event = "countdown",
                    in_s,
                    "pilot_battery_reserve"
                );
            }
            Some(BatteryStep::Fire { action, need }) => {
                self.fire_low_battery(action, need, pct, now_ms);
            }
        }
    }

    /// The countdown ran out: the return or the landing, then its
    /// announcement.
    fn fire_low_battery(&mut self, action: FailsafeAction, need: Need, pct: f32, now_ms: u64) {
        let land = action == FailsafeAction::Land;
        let res = self.apply_failsafe(action, now_ms);
        tracing::warn!(
            target: "ados_pilot",
            pct,
            need_pct = need.need_pct,
            basis = need.basis,
            return_s = need.return_s,
            action = need.action,
            event = "fired",
            refused = res.as_ref().err(),
            "pilot_battery_reserve"
        );
        if res.is_ok() && !land && self.family() == crate::modes::Family::Copter {
            // The shared return asked the FC for SmartRTL: its outcome (the
            // FC flying it, or the landing when it is refused) is announced
            // once known ([`Self::return_outcome`]).
            self.sup.return_battery_pct = Some(pct);
            return;
        }
        let banner_key = if land {
            "pilot.banner.low_battery_land"
        } else {
            "pilot.banner.low_battery_returning"
        };
        self.announce_low_battery(need.action, banner_key, pct, now_ms);
    }

    /// The low-battery action's announcement: the published action, a
    /// CRITICAL status line every surface lists, and the banner naming why.
    pub(in crate::core) fn announce_low_battery(
        &mut self,
        action: &'static str,
        banner_key: &str,
        pct: f32,
        now_ms: u64,
    ) {
        self.fs.low_batt_action = Some(action);
        let alert = if action == "land" {
            "alert.low_battery_land"
        } else {
            "alert.low_battery_rth"
        };
        self.fc.push_statustext(
            LOW_BATT_SEVERITY,
            crate::batt_failsafe::spec(alert).to_owned(),
            now_ms,
        );
        self.banner = Some(banner(
            banner_key,
            &[("pct", json!(whole_pct(pct)))],
            now_ms,
        ));
    }

    /// The operator stopped the low-battery countdown (Cancel, Pause). True
    /// when one was running.
    pub(in crate::core) fn cancel_low_battery(&mut self, by: &str) -> bool {
        let counting = self.fs.cancel();
        if counting {
            tracing::warn!(
                target: "ados_pilot",
                pct = self.fc.battery_pct.map(|s| s.v),
                event = "cancelled",
                by,
                "pilot_battery_reserve"
            );
        }
        counting
    }

    /// The FC stopped reporting its charge in flight: no low-battery return
    /// protects the vehicle any more, and the operator is told, once.
    fn battery_lost(&mut self, now_ms: u64) {
        let flying = self.fc.armed && !self.fc.landed();
        if self.fs.battery_lost || !flying || self.fc.battery_pct.is_none() {
            return;
        }
        self.fs.battery_lost = true;
        let key = "pilot.banner.battery_unknown";
        tracing::warn!(target: "ados_pilot", event = "unknown", "pilot_battery_reserve");
        self.fc.push_statustext(
            UNKNOWN_SEVERITY,
            crate::batt_failsafe::spec(key).to_owned(),
            now_ms,
        );
        self.banner = Some(banner(key, &[], now_ms));
    }

    /// The charge covers the way home again: the countdown stopped, its
    /// banner goes, and the next shortfall starts a fresh one (the operator's
    /// cancel is the one that waits for the charge to recover 5 %).
    fn withdraw_low_battery(&mut self, pct: f32, need_pct: f32, now_ms: u64) {
        if self
            .banner
            .as_ref()
            .is_some_and(|b| COUNTDOWN_BANNERS.contains(&b.text_key.as_str()))
        {
            self.banner = None;
        }
        tracing::warn!(
            target: "ados_pilot",
            pct,
            need_pct,
            event = "withdrawn",
            at_ms = now_ms,
            "pilot_battery_reserve"
        );
    }
}

/// A battery percentage as the whole number every surface prints.
fn whole_pct(pct: f32) -> i64 {
    pct.round() as i64
}
