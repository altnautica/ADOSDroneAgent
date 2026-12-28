//! Which drone of the slot registry the ground station's screens show.
//!
//! The operator's choice is kept by [`ados_link_model::selection`]. Every
//! drone's video is received whatever it is: it only names the drone whose link
//! the station's own status line, screens and mesh relays are about.

use std::path::Path;

use ados_link_model::config::{link_id, WfbConfig};
use ados_link_model::selection::{self, SELECTION_FILE};

use crate::fleet::{FleetRegistry, FleetSlot, FLEET_REGISTRY_PATH};

/// The drone on screen: the selected one while it is registered, else the only
/// one, else the one on the lowest slot. `None` with an empty fleet.
pub fn shown(registry: &FleetRegistry) -> Option<&FleetSlot> {
    shown_of(registry, Path::new(SELECTION_FILE))
}

/// [`shown`] with the choice kept at `chosen`.
pub fn shown_of<'a>(registry: &'a FleetRegistry, chosen: &Path) -> Option<&'a FleetSlot> {
    let selected = selection::load(chosen);
    let named = registry
        .slots()
        .find(|s| Some(s.device_id.as_str()) == selected.as_deref());
    named.or_else(|| registry.slots().min_by_key(|s| s.slot))
}

/// The slot of the drone on screen and the radio `link_id` it transmits its
/// video on. `None` with an empty fleet, when there is no drone to receive.
///
/// The mesh's receive roles carry one drone's fragments between the stations,
/// and key `wfb_rx -i` off this. Without it they ran on wfb-ng's default link id
/// 0, which no drone transmits on, and captured nothing.
pub fn shown_video_link() -> Option<(u8, u32)> {
    let fleet_id = WfbConfig::load_from(&ados_protocol::paths::config_path()).fleet_id;
    let registry = FleetRegistry::load(Path::new(FLEET_REGISTRY_PATH));
    let slot = shown(&registry)?.slot;
    Some((slot, link_id(fleet_id, slot)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screens_follow_the_choice_and_fall_back_to_the_lowest_slot() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("fleet-selection.json");
        let mut registry = FleetRegistry::default();
        assert!(shown_of(&registry, &chosen).is_none());
        registry.allocate("drone-0001").unwrap();
        registry.allocate("drone-0002").unwrap();
        let slot = |registry: &FleetRegistry| shown_of(registry, &chosen).map(|s| s.slot);
        assert_eq!(slot(&registry), Some(1));
        selection::store(&chosen, Some("drone-0002")).unwrap();
        assert_eq!(slot(&registry), Some(2));
        // The chosen drone left the fleet.
        registry.release("drone-0002");
        assert_eq!(slot(&registry), Some(1));
    }
}
