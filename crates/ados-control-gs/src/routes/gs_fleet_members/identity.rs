//! Which MAVLink system id each drone uses, on whatever link hears it.
//!
//! A drone's autopilot is heard three ways: in the status the drone answers
//! with, in its MAVLink over the hotspot and in its MAVLink over the radio. The
//! latest word counts. This is for the reader of the document only: nothing on
//! this station is sent by it, because two drones may use the same one.

use std::collections::HashMap;
use std::time::Duration;

use ados_groundlink::FleetSlot;
use serde_json::Value;

use super::poll::Telemetry;
use super::radio::RadioFacts;

/// How long the id of a drone nothing hears any more is still shown.
const KNOWN_FOR: Duration = Duration::from_secs(15);

/// What the document says of one drone's system id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Identity {
    /// The id it uses, `None` while unknown.
    pub system_id: Option<u8>,
    /// Another drone uses it as well.
    pub shared: bool,
}

/// What one pass heard.
pub struct Sources<'a> {
    pub slots: &'a [FleetSlot],
    pub telemetry: &'a HashMap<String, Telemetry>,
    pub radio: &'a RadioFacts,
    /// The MAVLink router's state snapshot.
    pub snapshot: Option<&'a Value>,
    pub now_ms: u64,
}

impl Sources<'_> {
    /// The id of the drone on `slot`, by the latest word.
    fn heard(&self, slot: &FleetSlot) -> Option<u8> {
        let own = self.telemetry.get(&slot.device_id).and_then(|t| {
            let age = Duration::from_millis(self.now_ms.saturating_sub(t.at_ms));
            Some((t.system_id?, age))
        });
        let radio = self.radio.system_ids.get(&slot.slot);
        let radio = radio.map(|s| (s.fc_system_id, s.age));
        [own, by_wifi(self.snapshot, &slot.device_id), radio]
            .into_iter()
            .flatten()
            .filter(|(id, age)| *id != 0 && *age < KNOWN_FOR)
            .min_by_key(|(_, age)| *age)
            .map(|(id, _)| id)
    }
}

/// The id the router hears on `device_id`'s hotspot link, and how long ago.
fn by_wifi(snapshot: Option<&Value>, device_id: &str) -> Option<(u8, Duration)> {
    let links = snapshot?.pointer("/fleet_lan/links")?.as_array()?;
    let link = links.iter().find(|l| l["device_id"] == device_id)?;
    let id = u8::try_from(link["system_id"].as_u64()?).ok()?;
    let age = Duration::from_millis(link["system_id_age_ms"].as_u64()?);
    Some((id, age))
}

/// What each drone's id is, by device id. A removed drone the radio still hears
/// counts as another user of its id.
pub fn identities(from: &Sources<'_>) -> HashMap<String, Identity> {
    let known: Vec<(&FleetSlot, Option<u8>)> =
        from.slots.iter().map(|s| (s, from.heard(s))).collect();
    let mut users: HashMap<u8, usize> = HashMap::new();
    for id in known.iter().filter_map(|(_, id)| *id) {
        *users.entry(id).or_default() += 1;
    }
    for (slot, heard) in &from.radio.system_ids {
        if from.slots.iter().all(|s| s.slot != *slot) {
            *users.entry(heard.fc_system_id).or_default() += 1;
        }
    }
    known
        .into_iter()
        .map(|(slot, system_id)| {
            let shared = system_id.is_some_and(|id| users[&id] > 1);
            let identity = Identity { system_id, shared };
            (slot.device_id.clone(), identity)
        })
        .collect()
}

#[cfg(test)]
#[path = "identity_tests.rs"]
mod tests;
