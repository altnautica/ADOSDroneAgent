//! What this ground station hears of its fleet over the long-range radio: who
//! is there, what each vehicle is doing and which system id each autopilot has.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use ados_groundlink::aux_peers::{slot_system_ids_from_sidecar, SlotSystemId};
use ados_groundlink::FleetSlot;
use ados_protocol::aux_mux::TO_DRONE_VERSION;
use ados_protocol::paths::{LINKED_PEERS_JSON, RELAYED_STATUS_JSON, RELAYED_STATUS_MAX_AGE_MS};
use serde_json::Value;

use super::poll::battery_pct;
use crate::linked_peers::fresh_linked_peer_rows_in;
use crate::routes::gs_fleet_bearer::phase::Phase;

/// A swarm row older than this no longer says what the drone is doing.
const SWARM_MAX_AGE_MS: u64 = ados_swarm::NEIGHBOR_STALE.as_millis() as u64;

/// One drone as the radio hears it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RadioPeer {
    pub armed: Option<bool>,
    /// When it was last heard, in unix milliseconds.
    pub last_seen_ms: u64,
    /// It says over the radio that its software is older than the channel commands
    /// for one drone go on, so it would ignore them.
    pub outdated: bool,
}

/// One vehicle whose MAVLink reaches this station.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vehicle {
    pub armed: Option<bool>,
    pub battery_pct: Option<f64>,
    /// `None` while it cannot be told.
    pub phase: Option<Phase>,
}

/// The fleet as the radio hears it now.
#[derive(Debug, Default)]
pub struct RadioFacts {
    /// The drones heard, by device id. One that went quiet is not here.
    pub peers: HashMap<String, RadioPeer>,
    pub system_ids: BTreeMap<u8, SlotSystemId>,
    /// Each vehicle whose MAVLink reaches this station, by fleet slot.
    pub vehicles: HashMap<u8, Vehicle>,
}

impl RadioFacts {
    /// Read the receive plane's sidecars under `run_dir`, the swarm table
    /// `swarm` and the vehicle snapshot `snapshot`, as of `now` unix seconds.
    pub fn read(
        run_dir: &Path,
        swarm: Option<&Value>,
        snapshot: Option<&Value>,
        slots: &[FleetSlot],
        now: f64,
    ) -> Self {
        let mut facts = Self {
            vehicles: vehicles(snapshot),
            ..Default::default()
        };
        for row in fresh_linked_peer_rows_in(&run_dir.join(LINKED_PEERS_JSON), now) {
            facts.heard(&row.device_id, row.last_seen_unix);
        }
        let relayed = ados_control_core::sidecar::read_versioned(
            &run_dir.join(RELAYED_STATUS_JSON),
            "relayed-status",
            std::time::SystemTime::now(),
        );
        if let Some(doc) = relayed.map(Value::Object) {
            let max_age = RELAYED_STATUS_MAX_AGE_MS as f64 / 1000.0;
            facts.system_ids = slot_system_ids_from_sidecar(&doc, now, max_age);
            facts.relayed(&doc, now);
        }
        facts.swarm(swarm, slots, now);
        facts
    }

    fn heard(&mut self, device_id: &str, at_unix: f64) -> &mut RadioPeer {
        let peer = self.peers.entry(device_id.to_string()).or_default();
        peer.last_seen_ms = peer.last_seen_ms.max((at_unix * 1000.0) as u64);
        peer
    }

    /// The drones that describe themselves over the auxiliary lane.
    fn relayed(&mut self, doc: &Value, now: f64) {
        let window = doc
            .get("status_stale_after_s")
            .and_then(Value::as_f64)
            .unwrap_or_default();
        let rows = doc.get("peers").and_then(Value::as_array);
        for row in rows.into_iter().flatten() {
            let at = |key: &str| row.get(key).and_then(Value::as_f64).unwrap_or_default();
            let at = at("status_at_unix").max(at("identity_at_unix"));
            if let Some(id) = row.get("device_id").and_then(Value::as_str) {
                if now - at <= window {
                    // Its own words are in `status`, while they are current.
                    let takes = row.get("status").map(|s| s["to_drone_version"].as_u64());
                    self.heard(id, at).outdated =
                        takes.is_some_and(|v| v != Some(TO_DRONE_VERSION.into()));
                }
            }
        }
    }

    /// The drones whose swarm beacon is heard, joined to the registry by slot.
    fn swarm(&mut self, table: Option<&Value>, slots: &[FleetSlot], now: f64) {
        let rows = table
            .and_then(|t| t.get("neighbors"))
            .and_then(Value::as_array);
        for row in rows.into_iter().flatten() {
            let number = |key: &str| row.get(key).and_then(Value::as_u64);
            let (Some(slot), Some(age_ms)) = (number("slot"), number("age_ms")) else {
                continue;
            };
            let ghost = row.get("ghost").and_then(Value::as_bool) == Some(true);
            let Some(drone) = slots.iter().find(|s| u64::from(s.slot) == slot) else {
                continue;
            };
            if ghost || age_ms > SWARM_MAX_AGE_MS {
                continue;
            }
            let peer = self.heard(&drone.device_id, now - age_ms as f64 / 1000.0);
            peer.armed = row.get("armed").and_then(Value::as_bool);
        }
    }
}

/// The fresh rows of the `relayed_vehicle` block, the shown one and the rest.
fn vehicles(snapshot: Option<&Value>) -> HashMap<u8, Vehicle> {
    let Some(shown) = snapshot.and_then(|s| s.get("relayed_vehicle")) else {
        return HashMap::new();
    };
    let others = shown.get("others").and_then(Value::as_array);
    std::iter::once(shown)
        .chain(others.into_iter().flatten())
        .filter(|v| v.get("fresh").and_then(Value::as_bool) == Some(true))
        .filter_map(|v| {
            let slot = u8::try_from(v.get("slot")?.as_u64()?).ok()?;
            let vehicle = v.get("vehicle")?;
            let read = Vehicle {
                armed: vehicle.get("armed").and_then(Value::as_bool),
                battery_pct: battery_pct(vehicle),
                phase: Phase::read(vehicle),
            };
            Some((slot, read))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_radio_facts_join_every_source_and_drop_the_stale() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_800_000_000.0;
        std::fs::write(
            dir.path().join(LINKED_PEERS_JSON),
            json!({"version": 1, "peers": [
                {"device_id": "drone-0001", "last_seen_unix": now - 2.0},
                {"device_id": "drone-0002", "last_seen_unix": now - 900.0},
            ]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(RELAYED_STATUS_JSON),
            json!({
                "version": 1, "wall_time_unix": now, "status_stale_after_s": 15.0,
                "peers": [
                    {"device_id": "drone-0001", "status_at_unix": now - 1.0,
                     "status": {"to_drone_version": TO_DRONE_VERSION}},
                    {"device_id": "drone-0006", "status_at_unix": now - 1.0,
                     "status": {"agent_version": "0.1.0"}},
                    {"device_id": "drone-0004", "status_at_unix": now - 40.0},
                ],
                "fleet_system_ids": [{"slot": 1, "fc_system_id": 1, "seen_at_unix": now}],
            })
            .to_string(),
        )
        .unwrap();
        let slot = |slot, id: &str| FleetSlot {
            slot,
            device_id: id.into(),
            ..Default::default()
        };
        let slots = [
            slot(1, "drone-0001"),
            slot(3, "drone-0003"),
            slot(5, "drone-0005"),
        ];
        let swarm = json!({"neighbors": [
            {"slot": 3, "age_ms": 500, "armed": true, "full_video": false, "ghost": false},
            {"slot": 5, "age_ms": 9000, "armed": true, "full_video": false, "ghost": true},
        ]});
        let snapshot = json!({"relayed_vehicle": {
            "fresh": true, "slot": 1, "system_id": 1, "vehicle": {"armed": false},
            "others": [
                {"fresh": true, "slot": 3, "system_id": 1, "vehicle": {"armed": true, "mode": "AUTO",
                    "landed_state": "landing", "battery": {"remaining": 40}}},
                {"fresh": false, "slot": 5, "system_id": 1, "vehicle": {"armed": true}},
            ],
        }});
        let facts = RadioFacts::read(dir.path(), Some(&swarm), Some(&snapshot), &slots, now);
        assert!(!facts.peers["drone-0001"].outdated);
        assert!(facts.peers["drone-0006"].outdated, "it does not say so");

        let mut heard: Vec<&str> = facts.peers.keys().map(String::as_str).collect();
        heard.sort_unstable();
        assert_eq!(heard, ["drone-0001", "drone-0003", "drone-0006"]);
        assert_eq!(
            facts.peers["drone-0001"].last_seen_ms,
            ((now - 1.0) * 1000.0) as u64
        );
        assert_eq!(facts.peers["drone-0001"].armed, None);
        assert_eq!(facts.peers["drone-0003"].armed, Some(true));
        assert_eq!(facts.system_ids[&1].fc_system_id, 1);
        let landing = Vehicle {
            armed: Some(true),
            battery_pct: Some(40.0),
            phase: Some(Phase::Landing),
        };
        let disarmed = Vehicle {
            armed: Some(false),
            battery_pct: None,
            phase: Some(Phase::Ground),
        };
        assert_eq!(facts.vehicles, HashMap::from([(1, disarmed), (3, landing)]));
    }

    #[test]
    fn a_station_with_no_radio_hears_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let facts = RadioFacts::read(dir.path(), None, None, &[], 1.0);
        assert!(facts.peers.is_empty() && facts.system_ids.is_empty());
    }
}
