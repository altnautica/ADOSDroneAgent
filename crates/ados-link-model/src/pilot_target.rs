//! Which drone a ground station's own controls fly.
//!
//! A ground station holds a fleet, and a stick frame is for one aircraft. The
//! drone is the one the operator selected ([`crate::selection`]) or, with
//! exactly one registered, that one, whichever link it is on. It is named by its
//! device id: the station's pilot relay finds the way to it. The native
//! controller and the cockpit ask the same question here, so the two never fly
//! different drones.
//!
//! An only drone becomes the selection when a second one joins, so the sticks stay
//! on it. Beyond that a selection is never guessed: with several drones and none
//! selected there is no target, although the screens then show the lowest slot.

use std::path::Path;
use std::time::SystemTime;

use ados_protocol::paths::FLEET_MEMBERS_JSON;
use ados_protocol::sidecar::read_fresh_from;
use serde::{Deserialize, Serialize};

use crate::fleet_members::FleetMembers;
use crate::selection;

/// Why the ground station's controls fly no drone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetBlock {
    /// Nothing is selected, and the fleet table that would name an only drone is
    /// missing or old: the control service is not running.
    NoFleetTable,
    /// No drone is registered.
    NoDrone,
    /// Several drones are registered and none is selected.
    NoneSelected,
}

impl TargetBlock {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoFleetTable => "no_fleet_table",
            Self::NoDrone => "no_drone",
            Self::NoneSelected => "none_selected",
        }
    }
}

/// The device id of the drone to fly, or why there is none.
pub type PilotTarget = Result<String, TargetBlock>;

/// The fleet table under `run_dir`, `None` while it is missing or old.
pub fn read_members(run_dir: &Path, now: SystemTime) -> Option<FleetMembers> {
    read_fresh_from(&run_dir.join(FLEET_MEMBERS_JSON), "fleet-members", now).fresh()
}

/// The target from one reading of the fleet table and the selection. The
/// selection alone is enough while there is no table.
pub fn select(members: Option<&FleetMembers>, selected: Option<&str>) -> PilotTarget {
    let Some(doc) = members else {
        return selected.map(str::to_owned).ok_or(TargetBlock::NoFleetTable);
    };
    selection::chosen(&doc.members, selected, |m| &m.device_id)
        .map(|m| m.device_id.clone())
        .ok_or(match doc.members.as_slice() {
            [] => TargetBlock::NoDrone,
            _ => TargetBlock::NoneSelected,
        })
}

/// The target as it is followed over time. A control service that restarts
/// leaves the table old for some seconds, and the only drone of a station, which
/// nobody had to select, goes on being flown through it.
#[derive(Debug, Default)]
pub struct TargetFollower {
    only: Option<String>,
}

impl TargetFollower {
    /// Read the fleet table under `run_dir` and the selection kept at `chosen`,
    /// and follow them.
    pub fn read(&mut self, run_dir: &Path, chosen: &Path, now: SystemTime) -> PilotTarget {
        let members = read_members(run_dir, now);
        self.update(members.as_ref(), selection::load(chosen).as_deref())
    }

    pub fn update(
        &mut self,
        members: Option<&FleetMembers>,
        selected: Option<&str>,
    ) -> PilotTarget {
        let target = select(members, selected);
        if target == Err(TargetBlock::NoFleetTable) {
            return self.only.clone().ok_or(TargetBlock::NoFleetTable);
        }
        self.only = target.clone().ok();
        target
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_members::FleetMember;

    /// Every drone on the factory system id: it says nothing about which is which.
    fn member(slot: u8) -> FleetMember {
        serde_json::from_value(serde_json::json!({
            "ap_id": null, "armed": null, "battery_pct": null, "bearer": "wifi", "detections_hz": null,
            "device_id": id(slot), "focus": false, "group": null,
            "last_seen_ms": null, "link_note": null, "moving": false, "name": format!("Drone {slot}"), "retry_pct": null,
            "rx_mbps": null, "signal_dbm": null, "slot": slot, "system_id": 1,
            "system_id_conflict": true, "tier": "grid", "tier_pinned": false, "via_router": false,
            "video": {"grid_kbps": null, "grid_path": null, "last_frame_age_ms": null,
                      "main_kbps": null, "main_path": null},
        }))
        .unwrap()
    }

    fn doc(slots: &[u8]) -> FleetMembers {
        FleetMembers {
            members: slots.iter().map(|s| member(*s)).collect(),
            ..Default::default()
        }
    }

    fn id(slot: u8) -> String {
        format!("drone-{slot:04}")
    }

    #[test]
    fn the_only_drone_needs_no_selection_and_several_do() {
        assert_eq!(select(Some(&doc(&[3])), None), Ok(id(3)));
        let two = doc(&[1, 2]);
        assert_eq!(select(Some(&two), None), Err(TargetBlock::NoneSelected));
        assert_eq!(select(Some(&two), Some(&id(2))), Ok(id(2)));
        // A drone that left the fleet is not the selection any more.
        let left = select(Some(&two), Some(&id(9)));
        assert_eq!(left, Err(TargetBlock::NoneSelected));
        assert_eq!(select(Some(&doc(&[])), None), Err(TargetBlock::NoDrone));
    }

    #[test]
    fn a_service_restart_keeps_the_drone_being_flown() {
        let mut f = TargetFollower::default();
        assert_eq!(f.update(None, None), Err(TargetBlock::NoFleetTable));
        // Selected: the choice is on disk, whoever restarts.
        assert_eq!(f.update(None, Some(&id(2))), Ok(id(2)));
        // The only one, never selected.
        assert_eq!(f.update(Some(&doc(&[1])), None), Ok(id(1)));
        assert_eq!(f.update(None, None), Ok(id(1)));
        assert_eq!(f.update(None, Some(&id(2))), Ok(id(2)));
        // A second one joined: nothing is guessed.
        let none = f.update(Some(&doc(&[1, 2])), None);
        assert_eq!(none, Err(TargetBlock::NoneSelected));
        assert_eq!(f.update(None, None), Err(TargetBlock::NoFleetTable));
    }

    #[test]
    fn a_restarted_reader_follows_the_kept_selection() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("fleet-selection.json");
        let body = serde_json::to_vec(&doc(&[1, 2])).unwrap();
        std::fs::write(dir.path().join(FLEET_MEMBERS_JSON), body).unwrap();
        selection::store(&chosen, Some(&id(2))).unwrap();
        let read = || TargetFollower::default().read(dir.path(), &chosen, SystemTime::now());
        assert_eq!(read(), Ok(id(2)));
        selection::store(&chosen, None).unwrap();
        assert_eq!(read(), Err(TargetBlock::NoneSelected));
    }
}
