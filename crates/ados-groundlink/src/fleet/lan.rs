//! The hotspot half of a registration: where a drone answers and the key it
//! answers to.

use std::net::Ipv4Addr;

use ados_protocol::fleet_join::secret_digest;
use ados_protocol::pairing_posture::constant_time_eq;
use serde::{Deserialize, Serialize};

use super::FleetRegistry;

/// How the ground station reaches a drone over its own hotspot.
///
/// Whether the drone is there now is not recorded here: this file changes only
/// when an address or a key does. The `fleet-members` sidecar says which link
/// each drone is on.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanLink {
    /// The drone's address on the hotspot.
    pub addr: Ipv4Addr,
    /// The pairing key the drone minted for this ground station. Never put on
    /// a wire: no route returns it.
    pub api_key: String,
}

/// Never prints the key.
impl std::fmt::Debug for LanLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanLink")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl FleetRegistry {
    /// Record that `device_id` answers at `addr` to `api_key`. Whether it is
    /// registered; a drone that is not gets no entry.
    ///
    /// An address belongs to one drone. Another entry still holding `addr` is
    /// a drone whose lease ran out, so its link is dropped: calling it there
    /// would hand its key to this one. It registers again as soon as it is back.
    pub fn register_lan(&mut self, device_id: &str, addr: Ipv4Addr, api_key: &str) -> bool {
        let Some(slot) = self.slot_of(device_id) else {
            return false;
        };
        for (held, entry) in &mut self.by_slot {
            if *held == slot {
                entry.key_digest = Some(secret_digest(api_key));
                entry.lan = Some(LanLink {
                    addr,
                    api_key: api_key.to_string(),
                });
            } else if entry.lan.as_ref().is_some_and(|lan| lan.addr == addr) {
                entry.lan = None;
            }
        }
        true
    }

    /// Whether `key` is the one `device_id` registered over the hotspot.
    pub fn recognises(&self, device_id: &str, key: &str) -> bool {
        self.slots()
            .find(|entry| entry.device_id == device_id)
            .and_then(|entry| entry.key_digest.as_deref())
            .is_some_and(|digest| {
                constant_time_eq(digest.as_bytes(), secret_digest(key).as_bytes())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 21);

    fn lan(reg: &FleetRegistry, slot: u8) -> Option<LanLink> {
        reg.slots().find(|s| s.slot == slot).unwrap().lan.clone()
    }

    #[test]
    fn a_reused_address_belongs_to_the_newest_drone_and_the_old_one_is_still_known() {
        let mut reg = FleetRegistry::default();
        reg.allocate("drone-0001").unwrap();
        reg.allocate("drone-0002").unwrap();
        assert!(reg.register_lan("drone-0001", ADDR, "key-one"));
        assert!(reg.register_lan("drone-0002", ADDR, "key-two"));

        assert_eq!(lan(&reg, 1), None, "its key must not go to the other drone");
        assert_eq!(lan(&reg, 2).unwrap().api_key, "key-two");
        assert!(reg.recognises("drone-0001", "key-one"));
        assert!(!reg.recognises("drone-0001", "key-two"));
        assert!(!reg.recognises("drone-0003", "key-one"));
    }

    #[test]
    fn an_unregistered_drone_gets_no_link_and_a_radio_one_no_recognition() {
        let mut reg = FleetRegistry::default();
        assert!(!reg.register_lan("drone-0001", ADDR, "key-one"));
        assert!(reg.is_empty());
        reg.allocate("drone-0001").unwrap();
        assert!(!reg.recognises("drone-0001", ""));
    }

    #[test]
    fn a_link_never_prints_its_key() {
        let link = LanLink {
            addr: ADDR,
            api_key: "ados_secret".into(),
        };
        assert!(!format!("{link:?}").contains("ados_secret"));
    }
}
