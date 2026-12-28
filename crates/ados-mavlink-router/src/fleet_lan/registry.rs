//! The fleet registry, as the MAVLink links need it.
//!
//! The control front writes the file ([`FLEET_REGISTRY_PATH`]), an object keyed
//! by slot. This crate does not depend on the one that owns the type: that
//! would link the radio receive plane into the flight-controller router for
//! a few fields.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::Path;

use serde::Deserialize;

/// Where the ground station keeps its fleet registry.
pub const FLEET_REGISTRY_PATH: &str = "/var/lib/ados/fleet.json";

#[derive(Deserialize)]
struct Row {
    device_id: String,
    #[serde(default)]
    lan: Option<Lan>,
    /// Set on the slot of a drone that was removed and may still listen.
    #[serde(default)]
    removed: Option<serde::de::IgnoredAny>,
}

/// Where a drone is on the station's hotspot.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Lan {
    pub addr: Ipv4Addr,
    /// The drone's pairing key. Never logged.
    pub api_key: String,
}

/// One drone of the fleet.
#[derive(Clone, PartialEq, Eq)]
pub struct Member {
    pub slot: u8,
    pub device_id: String,
    /// `None` for one that is reachable by radio alone.
    pub lan: Option<Lan>,
}

/// Read the registry at `path`. A missing file is an empty fleet; one that
/// cannot be read or parsed is an error, so the caller keeps the links it has.
pub async fn load(path: &Path) -> std::io::Result<Vec<Member>> {
    match tokio::fs::read(path).await {
        Ok(body) => parse(&body).map_err(std::io::Error::from),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The drones in `body`. The slot of a removed one is taken and not a member.
fn parse(body: &[u8]) -> serde_json::Result<Vec<Member>> {
    let rows: BTreeMap<u8, Row> = serde_json::from_slice(body)?;
    let members = rows.into_iter().filter(|(_, row)| row.removed.is_none());
    Ok(members
        .map(|(slot, row)| Member {
            slot,
            device_id: row.device_id,
            lan: row.lan,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_removed_drone_is_no_member_and_one_without_an_address_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.json");
        assert!(load(&path).await.unwrap().is_empty());

        // The registry as its owner writes it.
        std::fs::write(
            &path,
            r#"{"1":{"slot":1,"device_id":"drone-0001","paired_at_ms":5,"name":"One",
                "lan":{"addr":"192.168.4.21","api_key":"key-1"}},
               "2":{"slot":2,"device_id":"drone-0002","paired_at_ms":6,"relay_secret":"00"},
               "3":{"slot":3,"device_id":"drone-0003","paired_at_ms":7,
                "removed":{"at_ms":8}}}"#,
        )
        .unwrap();
        let fleet = load(&path).await.unwrap();
        let [one, two] = fleet.as_slice() else {
            panic!("two members")
        };
        assert_eq!((one.slot, one.device_id.as_str()), (1, "drone-0001"));
        let lan = one.lan.as_ref().unwrap();
        assert_eq!(lan.addr, Ipv4Addr::new(192, 168, 4, 21));
        assert_eq!(lan.api_key, "key-1");
        assert!(two.slot == 2 && two.lan.is_none());

        std::fs::write(&path, "{ half").unwrap();
        assert!(
            load(&path).await.is_err(),
            "a bad file is not an empty fleet"
        );
    }
}
