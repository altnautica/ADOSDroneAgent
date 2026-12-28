//! What is kept up with every drone that joined over Wi-Fi, on the hotspot or on
//! the operator's router: a poll of its vehicle state, whose answers are what says
//! the drone is there, and the lease on its video tier. One on the router is also
//! told where this station is ([`station_addr`]).
//!
//! How the last polls went is kept beside what the drone said
//! ([`Track`](super::router::Track)). A drone on the router is judged by it
//! ([`verdict`](crate::routes::gs_fleet_quality::verdict)).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_control_core::lan_links::LanLinks;
use ados_control_core::state::AppState;
use ados_groundlink::FleetSlot;
use ados_link_model::encoder::VideoTier;
use ados_link_model::fleet_members::Bearer;
use ados_protocol::pairing_posture::is_hotspot_addr;
use http::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use super::actions::lane_to;
use super::lane::{LanPeer, Lane, Sends};
use super::{gs_device_id, now_ms, station_addr, FleetControl};
use crate::routes::gs_fleet_bearer::phase::Phase;
use crate::routes::gs_fleet_quality::{TierLease, LEASE_HOLDER, LEASE_TTL};

const POLL_EVERY: Duration = Duration::from_secs(1);
/// Longer than the poll period, so a lost packet is resent within one poll
/// instead of costing it.
const POLL_TIMEOUT: Duration = Duration::from_millis(2500);
/// A poll that failed after this long was lost on the way. One that failed sooner
/// was turned away, as by a drone whose service restarts, which says nothing
/// about the link.
const LOST_AFTER: Duration = POLL_EVERY;
/// Served from memory on the drone, so asking every second costs it nothing.
const POLL_PATH: &str = "/api/telemetry";

const TIER_CHECK_EVERY: Duration = Duration::from_millis(500);
/// A drone with one encoder answers once the encoder has restarted.
const TIER_TIMEOUT: Duration = Duration::from_secs(10);
const TIER_PATH: &str = "/api/video/tier";
/// The lease of a drone whose tier goes over the radio because it signs its
/// writes: long, because every renewal costs airtime.
const RADIO_LEASE_TTL: Duration = Duration::from_secs(120);
const RADIO_LEASE_RENEW: Duration = Duration::from_secs(45);

/// What a drone says of its own end of its Wi-Fi link. A figure its driver does
/// not give is `None`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WifiSaid {
    pub bssid: Option<String>,
    pub signal_dbm: Option<i32>,
    pub tx_mbps: Option<f64>,
    pub retry_pct: Option<f64>,
}

/// What a drone last said about its vehicle and its link.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Telemetry {
    /// `None` while the drone does not hear its autopilot.
    pub armed: Option<bool>,
    pub battery_pct: Option<f64>,
    /// What it is doing, `None` while that cannot be told.
    pub phase: Option<Phase>,
    pub system_id: Option<u8>,
    /// How far its autopilot is with the system id of its slot.
    pub system_id_note: Option<String>,
    pub wifi: WifiSaid,
    /// When it answered, in unix milliseconds.
    pub at_ms: u64,
}

/// The charge left in a vehicle's telemetry.
pub fn battery_pct(vehicle: &Value) -> Option<f64> {
    vehicle.pointer("/battery/remaining")?.as_f64()
}

impl Telemetry {
    fn read(body: &Value, at_ms: u64) -> Self {
        Self {
            armed: body.get("armed").and_then(Value::as_bool),
            battery_pct: battery_pct(body),
            phase: Phase::read(body),
            system_id: body
                .get("fc_system_id")
                .and_then(Value::as_u64)
                .and_then(|id| u8::try_from(id).ok()),
            system_id_note: body
                .get("system_id_note")
                .and_then(Value::as_str)
                .map(str::to_owned),
            wifi: body
                .get("wifi")
                .and_then(|wifi| WifiSaid::deserialize(wifi).ok())
                .unwrap_or_default(),
            at_ms,
        }
    }
}

/// What a drone's task depends on: its Wi-Fi address and key, and the secret of
/// its radio relay.
type Way = (LanPeer, Option<String>);

/// One task per registered drone with a Wi-Fi address.
#[derive(Default)]
pub struct Workers {
    running: HashMap<String, (Way, JoinHandle<()>)>,
}

impl Workers {
    /// Match the running tasks to the registry: a new address, key or relay
    /// secret starts a drone's task over.
    pub fn reconcile(
        &mut self,
        slots: &[FleetSlot],
        control: &Arc<FleetControl>,
        state: &AppState,
    ) {
        let way = |slot: &FleetSlot| Some((LanPeer::of(slot)?, slot.relay_secret.clone()));
        self.running.retain(|id, (known, task)| {
            let slot = slots.iter().find(|s| s.device_id == *id);
            let keep = slot.and_then(way).as_ref() == Some(known) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for slot in slots {
            let Some(way) = way(slot) else {
                continue;
            };
            let id = slot.device_id.clone();
            self.running.entry(id).or_insert_with(|| {
                let (state, slot) = (state.clone(), slot.clone());
                let (peer, control) = (way.0.clone(), Arc::clone(control));
                let task = tokio::spawn(async move {
                    let lane = |control: &FleetControl| lane_to(&state, control, &slot);
                    let links = state.lan_links.clone();
                    let watch = watch(peer, Arc::clone(&control), links, lane);
                    if slot.via_router() {
                        let station = gs_device_id(&state);
                        let tell = station_addr::follow(&slot.device_id, &station, &control, lane);
                        tokio::join!(watch, tell);
                    } else {
                        watch.await;
                    }
                });
                (way, task)
            });
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        for (_, task) in self.running.values() {
            task.abort();
        }
    }
}

/// `lane` is the way to the drone now.
pub(super) async fn watch(
    peer: LanPeer,
    control: Arc<FleetControl>,
    links: LanLinks,
    lane: impl Fn(&FleetControl) -> Option<Lane>,
) {
    tokio::join!(
        poll(&peer, &control, &links),
        hold_tier(&peer, &control, &links, lane)
    );
}

async fn poll(peer: &LanPeer, control: &FleetControl, links: &LanLinks) {
    let mut tick = tokio::time::interval(POLL_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut refused = false;
    loop {
        tick.tick().await;
        let asked = Instant::now();
        let answer = control
            .http
            .call(peer, Method::GET, POLL_PATH, None, POLL_TIMEOUT)
            .await;
        match answer {
            Ok(answer) if answer.ok() => {
                refused = false;
                let now = Instant::now();
                links.mark(&peer.device_id, now);
                let said = Telemetry::read(&answer.body, now_ms());
                control.track(&peer.device_id, |t| t.answered(asked, now, &said.wifi));
                control.record_telemetry(&peer.device_id, said);
            }
            Ok(answer) if !refused => {
                refused = true;
                tracing::warn!(
                    device_id = %peer.device_id,
                    status = answer.status,
                    "fleet_drone_refused_status_poll"
                );
            }
            Ok(_) => {}
            Err(e) => {
                if asked.elapsed() >= LOST_AFTER {
                    control.track(&peer.device_id, |track| track.lost(asked));
                }
                tracing::debug!(device_id = %peer.device_id, error = %e, "fleet_drone_silent");
            }
        }
    }
}

async fn hold_tier(
    peer: &LanPeer,
    control: &FleetControl,
    links: &LanLinks,
    lane: impl Fn(&FleetControl) -> Option<Lane>,
) {
    // On the router the worst links need the lower tier most, and give no answer
    // in time to a poll. This request waits longer.
    let on_router = matches!(peer.addr.ip(), IpAddr::V4(ip) if !is_hotspot_addr(ip));
    let carried = || control.bearers.lock().bearer(&peer.device_id) == Bearer::Wifi;
    let mut lease = TierLease::default();
    let mut by_radio = false;
    let mut tick = tokio::time::interval(TIER_CHECK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if !links.is_live(&peer.device_id) && !(on_router && carried()) {
            continue;
        }
        let Some(lane) = lane(control) else {
            continue;
        };
        if lane.writes_by_radio() != by_radio {
            by_radio = !by_radio;
            lease = match by_radio {
                true => TierLease::renewed_every(RADIO_LEASE_RENEW),
                false => TierLease::default(),
            };
        }
        // The radio carries it: nobody watches it over Wi-Fi, and what it
        // sends there is what the radio lease asks for.
        if control.bearers.lock().bearer(&peer.device_id) == Bearer::Rtl {
            if lease.is_held() && give_back(&lane).await {
                lease = TierLease::default();
            }
            continue;
        }
        let Some(unfocused) = control.unfocused_tier(&peer.device_id) else {
            continue;
        };
        let focused = control.is_focused(&peer.device_id);
        let Some(tier) = lease.due(unfocused, focused, Instant::now()) else {
            continue;
        };
        let body = json!({
            "tier": tier,
            "holder": LEASE_HOLDER,
            "ttl_s": if by_radio { RADIO_LEASE_TTL } else { LEASE_TTL }.as_secs(),
        });
        match lane.post(TIER_PATH, &body, TIER_TIMEOUT).await {
            Ok(answer) if answer.ok() => {
                let dual = answer.body.get("dual").and_then(Value::as_bool);
                lease.taken(tier, dual, Instant::now());
            }
            Ok(answer) if answer.signs_writes() => {
                lease.failed(Instant::now());
                if let Some(sends) = read_sends(&lane).await {
                    control.http.note_sends(&peer.device_id, sends);
                }
            }
            other => {
                lease.failed(Instant::now());
                let why = other.map_or_else(|e| e, |answer| answer.reason());
                tracing::debug!(
                    device_id = %peer.device_id,
                    tier = %tier,
                    error = %why,
                    "fleet_tier_not_taken"
                );
            }
        }
    }
}

/// What a drone streams that does not take its tier from here.
async fn read_sends(lane: &Lane) -> Option<Sends> {
    let answer = lane.get(TIER_PATH, TIER_TIMEOUT).await.ok()?;
    Some(Sends {
        tier: VideoTier::parse(answer.body.get("tier")?.as_str()?)?,
        dual: answer.body.get("dual")?.as_bool()?,
    })
}

/// Let go of the drone's tier; whether it took it.
async fn give_back(lane: &Lane) -> bool {
    let path = format!("{TIER_PATH}?holder={LEASE_HOLDER}");
    let answer = lane.delete(&path, TIER_TIMEOUT).await;
    answer.is_ok_and(|answer| answer.ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drone_that_does_not_hear_its_autopilot_is_not_disarmed() {
        let read = |body: Value| Telemetry::read(&body, 7);
        assert_eq!(
            read(
                json!({"armed": true, "battery": {"remaining": 81}, "fc_system_id": 3,
                "landed_state": "in_air", "mode": "LOITER",
                "system_id_note": "Taking slot number 4"})
            ),
            Telemetry {
                armed: Some(true),
                battery_pct: Some(81.0),
                phase: Some(Phase::Steady),
                system_id: Some(3),
                system_id_note: Some("Taking slot number 4".into()),
                at_ms: 7,
                ..Default::default()
            }
        );
        let silent = read(json!({"fc_reachable": false}));
        assert_eq!((silent.armed, silent.system_id), (None, None));
    }

    #[test]
    fn a_drone_says_how_its_wifi_is_as_far_as_its_driver_knows() {
        let read = |body: Value| Telemetry::read(&body, 7).wifi;
        let said = json!({"wifi": {"bssid": "02:00:00:00:01:01", "signal_dbm": -61,
            "tx_mbps": 292.5, "retry_pct": null}});
        assert_eq!(
            read(said),
            WifiSaid {
                bssid: Some("02:00:00:00:01:01".into()),
                signal_dbm: Some(-61),
                tx_mbps: Some(292.5),
                retry_pct: None,
            }
        );
        assert_eq!(read(json!({"armed": false})), WifiSaid::default());
    }
}
