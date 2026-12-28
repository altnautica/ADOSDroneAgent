//! Which link carries each drone, decided here once for the whole station.
//!
//! [`Board`] applies the station's link rule ([`ados_link_model::link_choice`])
//! to what is heard of each drone, five times a second: it leaves Wi-Fi when that
//! is lost and the radio hears the drone, and goes back after ten clean seconds
//! and no sooner than twenty after the last move. [`FleetControl`] lays the
//! answer over the fleet document as `bearer`; video, boxes and requests follow
//! it. The MAVLink router and the pilot relay leave a silent link on their own
//! hearing, half a second in, and take only the way back from here. While this
//! service restarts they stay on the link that works.
//!
//! What is heard of a drone's Wi-Fi link comes from the MAVLink router
//! ([`RouterLink`]), which has a connection to it and pings a quiet one. Only for
//! a drone the router has never heard does the once-a-second status poll stand
//! in, which takes seconds to notice a loss.
//!
//! * [`balance`] moves drones for the sake of the airtime, in steady flight or on
//!   the ground only ([`phase`]), and [`moves`] carries it out;
//! * [`air`] says what every drone may send on its radio channel, and
//!   [`radio_tier`] tells the drones.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_control_core::lan_links::LAN_LIVE_WINDOW;
use ados_control_core::state::AppState;
use ados_link_model::fleet_members::Bearer;
use ados_link_model::link_choice::{LinkChoice, Sight, Why, RADIO_HEARD_FOR, WIFI_LOST_AFTER};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::MissedTickBehavior;

use super::gs_fleet_members::FleetControl;

pub mod air;
pub mod balance;
pub mod moves;
pub mod phase;
pub mod radio_tier;

const DECIDE_EVERY: Duration = Duration::from_millis(200);

/// How long the router has to follow a move decided here. Later than this, a
/// drone it still carries on the radio has lost Wi-Fi once more.
const ROUTER_FOLLOWS: Duration = Duration::from_secs(5);

/// The MAVLink router's word on one drone, out of its state snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct RouterLink {
    /// The link it sends the drone's commands over.
    pub carrier: Bearer,
    pub connected: bool,
    /// How long nothing came from the drone over Wi-Fi; `None` when nothing
    /// ever did.
    pub wifi_silent_ms: Option<u64>,
    /// How long Wi-Fi has been up without a loss.
    pub wifi_clean_ms: u64,
    /// How long nothing came from its autopilot over the radio.
    pub radio_silent_ms: Option<u64>,
}

/// The router's links in `snapshot`, by device id.
pub fn router_links(snapshot: &Value) -> HashMap<String, RouterLink> {
    let links = snapshot
        .pointer("/fleet_lan/links")
        .and_then(Value::as_array);
    links
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = row.get("device_id")?.as_str()?.to_string();
            Some((id, RouterLink::deserialize(row).ok()?))
        })
        .collect()
}

/// What is heard of one drone now.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    pub router: Option<RouterLink>,
    /// How long ago it answered a request over the hotspot.
    pub answered: Option<Duration>,
    /// The receive plane hears its agent on the radio.
    pub on_radio: bool,
}

#[derive(Default)]
struct Drone {
    choice: LinkChoice,
    seen: Sight,
    /// Since when it has answered requests over the hotspot.
    answers_since: Option<Instant>,
    /// The hotspot it was moved off to make room there.
    parked: Option<String>,
}

impl Drone {
    /// How it is heard now. A silence too short to be caught in a reading still
    /// shows in the router having left the link.
    fn sight(&mut self, now: Instant, reading: &Reading) -> Sight {
        let answers = reading.answered.is_some_and(|ago| ago < LAN_LIVE_WINDOW);
        self.answers_since = self.answers_since.or(Some(now)).filter(|_| answers);
        let router = reading.router.unwrap_or_default();
        let within = |ms: Option<u64>, limit| ms.map(|ms| Duration::from_millis(ms) < limit);
        let radio = within(router.radio_silent_ms, RADIO_HEARD_FOR).unwrap_or(reading.on_radio);
        let Some(heard) = within(router.wifi_silent_ms, WIFI_LOST_AFTER) else {
            let clean = self.answers_since.map(|at| now.duration_since(at));
            return Sight {
                wifi: answers,
                wifi_clean: clean.unwrap_or_default(),
                radio,
            };
        };
        let followed = self.choice.since_move(now);
        let router_left = router.carrier == Bearer::Rtl
            && self.choice.carrier() == Bearer::Wifi
            && followed.is_none_or(|ago| ago >= ROUTER_FOLLOWS);
        Sight {
            wifi: heard && router.connected && !router_left,
            wifi_clean: Duration::from_millis(router.wifi_clean_ms),
            radio,
        }
    }

    fn bearer(&self) -> Bearer {
        match self.choice.carrier() {
            // Its agent may answer requests on a hotspot the router cannot open
            // a stream on.
            Bearer::Wifi if self.seen.wifi || self.answers_since.is_some() => Bearer::Wifi,
            Bearer::Rtl if self.seen.radio => Bearer::Rtl,
            _ => Bearer::None,
        }
    }
}

/// The link of every drone, with the clock passed in.
#[derive(Default)]
pub struct Board {
    drones: BTreeMap<String, Drone>,
}

impl Board {
    /// Settle `device_id`'s link on `reading`; why it moved, if it did.
    pub fn decide(&mut self, now: Instant, device_id: &str, reading: &Reading) -> Option<Why> {
        let drone = match self.drones.get_mut(device_id) {
            Some(drone) => drone,
            None => {
                // This service restarted while the router kept flying it.
                let carried = reading.router.map(|r| r.carrier);
                let choice = match carried.filter(|c| *c == Bearer::Rtl) {
                    Some(carrier) => LinkChoice::taken_over(carrier, now),
                    None => LinkChoice::default(),
                };
                let id = device_id.to_string();
                self.drones.entry(id).or_insert(Drone {
                    choice,
                    ..Drone::default()
                })
            }
        };
        drone.seen = drone.sight(now, reading);
        let wanted = match drone.parked {
            Some(_) => Bearer::Rtl,
            None => Bearer::Wifi,
        };
        let why = drone.choice.decide(now, drone.seen, Some(wanted));
        if drone.choice.carrier() == Bearer::Wifi && why == Some(Why::RadioLost) {
            drone.parked = None;
        }
        why
    }

    /// The link that carries `device_id`; `None` while it is heard on neither.
    pub fn bearer(&self, device_id: &str) -> Bearer {
        self.drones
            .get(device_id)
            .map_or(Bearer::None, Drone::bearer)
    }

    /// Whether `device_id` can be asked something over the hotspot now, also
    /// when its traffic was moved off it.
    pub fn answers_on_wifi(&self, device_id: &str) -> bool {
        self.drones
            .get(device_id)
            .is_some_and(|d| match d.bearer() {
                Bearer::Wifi => true,
                Bearer::Rtl => d.parked.is_some() && d.seen.wifi,
                Bearer::None => false,
            })
    }

    /// Whether the radio hears `device_id`.
    pub fn on_radio(&self, device_id: &str) -> bool {
        self.drones.get(device_id).is_some_and(|d| d.seen.radio)
    }

    /// Whether `device_id` may be moved again.
    pub fn rested(&self, device_id: &str, now: Instant) -> bool {
        let drone = self.drones.get(device_id);
        drone.is_some_and(|d| d.choice.rested(now))
    }

    /// Carry `device_id` on the radio, to make room on hotspot `ap`.
    pub fn park(&mut self, device_id: &str, ap: &str) {
        if let Some(drone) = self.drones.get_mut(device_id) {
            drone.parked = Some(ap.to_string());
        }
    }

    /// Let `device_id` back on the hotspot.
    pub fn unpark(&mut self, device_id: &str) {
        if let Some(drone) = self.drones.get_mut(device_id) {
            drone.parked = None;
        }
    }

    pub fn is_parked(&self, device_id: &str) -> bool {
        let drone = self.drones.get(device_id);
        drone.is_some_and(|d| d.parked.is_some())
    }

    /// Forget every drone `keep` refuses.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.drones.retain(|id, _| keep(id));
    }

    /// What an operator should know about `device_id`'s link. `radio` says
    /// whether this station has a long-range radio at all.
    pub fn note(&self, device_id: &str, radio: bool) -> Option<String> {
        let drone = self.drones.get(device_id)?;
        let seen = drone.seen;
        match (drone.choice.carrier(), &drone.parked) {
            (Bearer::Rtl, Some(ap)) => {
                Some(format!("Moved to the radio to make room on hotspot {ap}."))
            }
            (Bearer::Rtl, None) if seen.wifi => {
                Some("Wi-Fi is back. The drone returns to it once it has been steady.".into())
            }
            // One that never joined the hotspot has lost nothing.
            (Bearer::Rtl, None) if drone.choice.since_move(Instant::now()).is_some() => {
                Some("Wi-Fi is lost. The radio carries this drone.".into())
            }
            (Bearer::Wifi, _) if !seen.wifi && !seen.radio => {
                Some("Wi-Fi does not answer and the radio does not hear this drone.".into())
            }
            (Bearer::Wifi, _) if radio && !seen.radio => {
                Some("No backup: the radio does not hear this drone.".into())
            }
            _ => None,
        }
    }
}

/// Decide every drone's link until the process exits. A move is published at
/// once rather than with the next pass.
pub async fn run(state: AppState, control: Arc<FleetControl>) {
    let mut tick = tokio::time::interval(DECIDE_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if control.decide_bearers(&state, Instant::now()) {
            control.write_sidecar(&state.paths.run_dir).await;
        }
    }
}

#[cfg(test)]
#[path = "gs_fleet_bearer/tests.rs"]
mod tests;
