//! The slots of removed drones that did not confirm.
//!
//! A drone that joined holds the fleet's one radio key, its slot and the system
//! id that follows from it. Removing it here changes none of that. Until it says
//! it dropped them, a new drone on the same slot would share its radio channel,
//! and the removed one's traffic would make the new one look reachable. (A
//! command names the device as well, so it reaches only the drone it is for.) So the slot stays out of use
//! until the drone confirms, an operator releases it, or the station runs on
//! another radio key.

use serde::{Deserialize, Serialize};

use super::{now_unix_ms, FleetRegistry, FleetSlot, FLEET_MAX_SLOTS};

/// A drone's removal that it has not confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    /// Integer unix milliseconds.
    pub at_ms: u64,
    /// Why it did not confirm, in words for the operator.
    pub reason: String,
    /// The public name of the radio key the station ran on then
    /// (`ados_link_model::fleet_key`); `None` when it had none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio_key: Option<String>,
}

impl FleetRegistry {
    /// `device_id`'s entry, registered or reserved.
    pub(super) fn entry_of_any(&mut self, device_id: &str) -> Option<&mut FleetSlot> {
        self.by_slot
            .values_mut()
            .find(|s| s.device_id == device_id.trim())
    }

    /// Take `device_id` out of the fleet and hold its slot back. How to reach it
    /// is kept, so that it can be asked again. Whether it was registered.
    pub fn reserve(&mut self, device_id: &str, reason: &str, radio_key: Option<String>) -> bool {
        let Some(entry) = self.entry_mut(device_id) else {
            return false;
        };
        entry.removed = Some(Removed {
            at_ms: now_unix_ms(),
            reason: reason.to_owned(),
            radio_key,
        });
        true
    }

    /// Every reserved slot with its removal, in ascending slot order.
    pub fn reserved(&self) -> impl Iterator<Item = (&FleetSlot, &Removed)> {
        self.by_slot
            .values()
            .filter_map(|s| Some((s, s.removed.as_ref()?)))
    }

    /// Every slot a drone may transmit on: the registered and the reserved ones.
    /// The station listens on a reserved slot so that it can still ask its drone.
    pub fn audible(&self) -> impl Iterator<Item = &FleetSlot> {
        self.by_slot.values()
    }

    /// Whether `device_id` was removed and its slot is reserved.
    pub fn is_reserved(&self, device_id: &str) -> bool {
        self.reserved().any(|(s, _)| s.device_id == device_id)
    }

    /// Free the reserved `slot`. Whether it was reserved.
    pub fn release_reserved(&mut self, slot: u8) -> bool {
        let reserved = self.reserved().any(|(s, _)| s.slot == slot);
        reserved && self.by_slot.remove(&slot).is_some()
    }

    /// Free the slot reserved for `device_id`, which confirmed. Whether there
    /// was one: the drone may have joined again since it was asked.
    pub fn confirm_removed(&mut self, device_id: &str) -> bool {
        let slot = self
            .reserved()
            .find(|(s, _)| s.device_id == device_id)
            .map(|(s, _)| s.slot);
        slot.is_some_and(|slot| self.release_reserved(slot))
    }

    /// Free the slots whose drones hold another radio key than `radio_key`, the
    /// one the station runs on: nothing they send is heard here any more.
    /// Whether one was freed.
    pub fn free_rekeyed(&mut self, radio_key: &str) -> bool {
        let before = self.by_slot.len();
        self.by_slot.retain(|_, s| {
            s.removed
                .as_ref()
                .is_none_or(|r| r.radio_key.as_deref() == Some(radio_key))
        });
        self.by_slot.len() != before
    }

    /// Put an entry back as it was before a change that did not come about.
    pub fn put_back(&mut self, entry: FleetSlot) {
        self.by_slot.insert(entry.slot, entry);
    }

    /// Why no drone can be added, once [`allocate`](Self::allocate) said so.
    pub fn full_message(&self) -> String {
        let reserved: Vec<String> = self.reserved().map(|(s, _)| s.slot.to_string()).collect();
        if reserved.is_empty() {
            return format!("All {FLEET_MAX_SLOTS} fleet slots are taken. Remove a drone first.");
        }
        format!(
            "No fleet slot is free. Reserved for removed drones that did not confirm: {}. \
             Turn such a drone on so that it can confirm, or release its slot.",
            reserved.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fleet_of(n: u8) -> FleetRegistry {
        let mut registry = FleetRegistry::default();
        for i in 1..=n {
            registry.allocate(&format!("drone-{i:04}")).unwrap();
        }
        registry
    }

    #[test]
    fn a_reserved_slot_goes_to_nobody_but_its_own_drone() {
        let mut registry = fleet_of(2);
        assert!(registry.reserve("drone-0001", "off", None));
        assert_eq!((registry.len(), registry.slot_of("drone-0001")), (1, None));
        assert!(registry.entry_mut("drone-0001").is_none());
        assert_eq!(registry.allocate("drone-0009"), Some(3));

        // It survives a restart of the station.
        let body = serde_json::to_vec(&registry).unwrap();
        let mut registry: FleetRegistry = serde_json::from_slice(&body).unwrap();
        assert!(registry.is_reserved("drone-0001"));
        assert_eq!(registry.allocate("drone-0001"), Some(1));
        assert!(!registry.is_reserved("drone-0001"));
        assert_eq!(registry.len(), 3);
    }

    #[test]
    fn a_reservation_ends_by_confirmation_by_hand_or_with_a_new_radio_key() {
        let mut registry = fleet_of(4);
        for id in ["drone-0001", "drone-0002", "drone-0003"] {
            assert!(registry.reserve(id, "off", Some("aa".into())));
        }
        assert!(registry.confirm_removed("drone-0001"));
        assert!(!registry.confirm_removed("drone-0004"), "it is a member");
        assert!(registry.release_reserved(2));
        assert!(!registry.release_reserved(4), "it is a member's");
        assert!(!registry.free_rekeyed("aa"));
        assert!(registry.free_rekeyed("bb"));
        assert_eq!(registry.reserved().count(), 0);
        assert_eq!(registry.slot_of("drone-0004"), Some(4));
        assert_eq!(registry.allocate("drone-0009"), Some(1));
    }

    #[test]
    fn a_full_fleet_says_when_a_slot_is_only_reserved() {
        let mut registry = fleet_of(FLEET_MAX_SLOTS);
        assert_eq!(registry.allocate("drone-9999"), None);
        assert!(registry.full_message().starts_with("All "));
        registry.reserve("drone-0007", "off", None);
        assert_eq!(registry.allocate("drone-9999"), None);
        assert!(registry.full_message().contains("did not confirm: 7."));
        assert_eq!(registry.allocate("drone-0007"), Some(7));
    }
}
