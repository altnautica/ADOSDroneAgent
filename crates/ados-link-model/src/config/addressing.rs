//! The fleet addressing a drone holds in its config document: writing what a
//! ground station issued, and what a paired drone takes until it is issued one.

use ados_config::store::section_path;
use serde_norway::{Mapping, Value};

use super::{fleet_identity_error, WfbConfig, FIRST_DRONE_SLOT, FLEET_MAX_SLOTS, SLOT_GROUND};

/// The fleet addressing a bind assigns, persisted alongside the pair state.
///
/// A drone's slot is ISSUED by the ground station's `FleetRegistry` at pair
/// time and written here; it is never negotiated at runtime. Two drones sharing
/// a slot share a wfb-ng `channel_id`, and the `Aggregator` re-inits its FEC
/// decoder on every foreign session packet, so the pair thrash each other about
/// once a second — which presents as unexplained link loss, not as a config
/// fault. The ground station always takes slot 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FleetIdentity {
    pub fleet_id: u16,
    pub fleet_slot: u8,
}

/// Write the fleet addressing a ground station issued into
/// `video.wfb.fleet_id` / `fleet_slot`. Pure.
pub fn apply_fleet_fields(root: &mut Mapping, fleet: FleetIdentity) {
    let wfb = section_path(root, &["video", "wfb"]);
    wfb.insert(
        Value::String("fleet_id".to_string()),
        Value::Number(fleet.fleet_id.into()),
    );
    wfb.insert(
        Value::String("fleet_slot".to_string()),
        Value::Number(fleet.fleet_slot.into()),
    );
}

/// The addressing a drone takes when it records a pair but holds none its
/// radio accepts, `None` when it already holds a usable one.
///
/// An auto-pair bind carries no fleet assignment, neither slot nor fleet id:
/// the device id that the ground's registry issues slots against is not known
/// to the ground until the drone's presence beacon is decoded. A drone left on
/// slot 0 (every fresh install's value) parks its radio, so that beacon is
/// never sent and the slot is never issued. Instead it takes
/// [`FIRST_DRONE_SLOT`] of the default fleet, which every ground listens on
/// for a drone it has not registered (a ground on another fleet through its
/// provisional link; the slot is also the registry's first issue, so the lone
/// drone of a fresh pair usually keeps it). The ground enrols it from that
/// beacon and its slot reconciler delivers the slot the registry holds
/// together with the ground's own fleet id, which replace these.
///
/// Only the unusable half is replaced: a reserved fleet id 0 becomes the
/// radio's default fleet, an unusable slot becomes the first slot, and a
/// usable half the config already carries is kept. An absent field reads as
/// the radio's default and "usable" is the radio's own rule, so this never
/// disagrees with what the radio would do with the same file.
pub fn unissued_drone_fleet(root: &Mapping) -> Option<FleetIdentity> {
    let defaults = WfbConfig::default();
    let field = |key: &str| {
        root.get("video")
            .and_then(|v| v.get("wfb"))
            .and_then(|v| v.get(key))
            .and_then(Value::as_u64)
    };
    // A value too wide for its field is as unusable as a reserved one.
    let fleet_id = field("fleet_id").map_or(defaults.fleet_id, |v| u16::try_from(v).unwrap_or(0));
    let fleet_slot =
        field("fleet_slot").map_or(defaults.fleet_slot, |v| u8::try_from(v).unwrap_or(u8::MAX));
    // A usable address (no refusal) is kept as it is: nothing to provide.
    fleet_identity_error(fleet_id, fleet_slot, false)?;
    Some(FleetIdentity {
        fleet_id: if fleet_id == 0 {
            defaults.fleet_id
        } else {
            fleet_id
        },
        fleet_slot: if fleet_slot == SLOT_GROUND || fleet_slot > FLEET_MAX_SLOTS {
            FIRST_DRONE_SLOT
        } else {
            fleet_slot
        },
    })
}
