//! What a drone remembers about the ground station whose fleet it joined.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Where a drone records the fleet it joined over Wi-Fi. The supervisor writes
/// it on the ground station's answer, and `ados-control` when the ground station
/// tells the drone its new address. The supervisor removes it when the node is
/// unpaired, and `ados-control` does when the ground station removes the drone.
/// Each of them holds the pairing's writer lock for a write.
pub const MEMBERSHIP_FILE: &str = "/etc/ados/fleet-membership.json";

/// The fleet a drone joined over the ground station's hotspot or its router.
///
/// It names no secret, so every service may read it: the network's passphrase
/// is NetworkManager's and the drone's own key is in `pairing.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetMembership {
    /// The ground station's device id.
    pub gs_device_id: String,
    /// The ground station's address on that network.
    pub gs_addr: Ipv4Addr,
    /// The ground station's public key, as the join file named it: every later
    /// registration is sealed to it too.
    pub gs_key: String,
    /// The network's name.
    pub ssid: String,
    /// The slot the ground station issued.
    pub slot: u8,
    /// The digest of the token this drone joined with, which recognises a join
    /// file it has already used (see [`super::secret_digest`]).
    pub token_digest: String,
}

impl FleetMembership {
    /// The membership at `path`; `None` when there is none or it cannot be
    /// read as one.
    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// Record the membership at `path`.
    pub fn store(&self, path: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::sidecar::write_atomic(path, &body, 0o644)
    }
}

/// This drone's membership: `Some` exactly while it belongs to a fleet it
/// joined over Wi-Fi.
pub fn membership() -> Option<FleetMembership> {
    FleetMembership::load(Path::new(MEMBERSHIP_FILE))
}

/// This node's address on the network that holds `gs_addr`; `None` while it is not
/// on it.
pub fn address_toward(gs_addr: Ipv4Addr) -> Option<Ipv4Addr> {
    // Connecting a datagram socket sends nothing: it only asks the kernel which
    // of this node's addresses it would use.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((gs_addr, super::JOIN_PORT)).ok()?;
    let IpAddr::V4(own) = socket.local_addr().ok()?.ip() else {
        return None;
    };
    on_same_network(own, gs_addr).then_some(own)
}

/// Whether `own` is a client address on the network that holds `gs_addr`. With
/// that out of reach the kernel answers with the address toward the default
/// gateway, on some other network.
fn on_same_network(own: Ipv4Addr, gs_addr: Ipv4Addr) -> bool {
    own != gs_addr && own.octets()[..3] == gs_addr.octets()[..3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_address_on_the_ground_stations_network_counts() {
        let gs = Ipv4Addr::new(192, 168, 4, 1);
        assert!(on_same_network(Ipv4Addr::new(192, 168, 4, 21), gs));
        assert!(!on_same_network(Ipv4Addr::new(192, 168, 1, 21), gs));
        assert!(!on_same_network(gs, gs));
    }

    #[test]
    fn a_membership_reads_back_and_a_damaged_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet-membership.json");
        assert_eq!(FleetMembership::load(&path), None);
        let joined = FleetMembership {
            gs_device_id: "ground-0001".into(),
            gs_addr: Ipv4Addr::new(192, 168, 4, 1),
            gs_key: "0c".repeat(32),
            ssid: "ADOS-GS-FIELD".into(),
            slot: 3,
            token_digest: crate::fleet_join::secret_digest("token"),
        };
        joined.store(&path).unwrap();
        assert_eq!(FleetMembership::load(&path), Some(joined));
        std::fs::write(&path, "{").unwrap();
        assert_eq!(FleetMembership::load(&path), None);
    }
}
