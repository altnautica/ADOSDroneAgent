use super::*;

#[test]
fn manager_enabled_channels_default_empty() {
    // Until prepare_interfaces runs, the permitted set is empty (the acquirer
    // reads empty as "do not restrict").
    let m = WfbRxManager::new(WfbConfig::default());
    assert!(m.enabled_channels().is_empty());
}

/// The receiver tunes the channel the regulatory gate verified: a rendezvous
/// pin wins over the home channel, exactly as on the drone, so both rigs
/// meet where the gate looked.
#[test]
fn the_receiver_tunes_the_rendezvous_channel() {
    let pinned = WfbConfig {
        channel: 149,
        rendezvous_channel: Some(153),
        ..WfbConfig::default()
    };
    assert_eq!(WfbRxManager::new(pinned).channel(), 153);
    let unpinned = WfbConfig {
        channel: 157,
        ..WfbConfig::default()
    };
    assert_eq!(WfbRxManager::new(unpinned).channel(), 157);
}

#[test]
fn an_empty_registry_still_yields_one_receivable_slot() {
    // A freshly-imaged ground station has no registry. Returning the empty
    // set would spawn ZERO receivers and leave the rig structurally deaf
    // with nothing logged as wrong, so it falls back to the slot
    // `FleetRegistry::allocate` issues first — where the first provisioned
    // drone will be.
    let slots = fleet_slots(&crate::fleet::FleetRegistry::default());
    assert_eq!(slots, vec![FIRST_DRONE_SLOT]);

    let mut registry = crate::fleet::FleetRegistry::default();
    assert_eq!(registry.allocate("first-drone"), Some(FIRST_DRONE_SLOT));
}

#[test]
fn registered_slots_drive_the_receive_chain_in_ascending_order() {
    // The lowest registered slot is the PRIMARY (its video RX anchors the
    // generation), so the order is load-bearing, not cosmetic.
    let mut registry = crate::fleet::FleetRegistry::default();
    registry.allocate("drone-a").unwrap();
    registry.allocate("drone-b").unwrap();
    registry.allocate("drone-c").unwrap();
    registry.release("drone-a");
    // Slot 1 is free again, so the survivors are 2 and 3 and the primary
    // stays 2 — never the provisional 1 with nobody registered on it. Slot 1
    // is still heard, after them, for a drone bound with no issued slot.
    assert_eq!(fleet_slots(&registry), vec![2, 3, FIRST_DRONE_SLOT]);
}

#[test]
fn the_provisional_slot_is_heard_beside_any_registry() {
    // An auto-paired drone transmits on the first slot until the registry
    // issues its own. A ground deaf to that slot could never decode its
    // beacon, so it could never enrol it or tell it where to go.
    for drones in 0..4usize {
        let mut registry = crate::fleet::FleetRegistry::default();
        for i in 0..drones {
            registry.allocate(&format!("drone-{i:04}")).unwrap();
        }
        if drones > 0 {
            registry.release("drone-0000");
        }
        let slots = fleet_slots(&registry);
        assert!(slots.contains(&FIRST_DRONE_SLOT), "{drones}: {slots:?}");
        let unique: std::collections::BTreeSet<u8> = slots.iter().copied().collect();
        assert_eq!(unique.len(), slots.len(), "no slot twice: {slots:?}");
    }
    // A registry that holds slot 1 lists it once, as the primary.
    let mut registry = crate::fleet::FleetRegistry::default();
    registry.allocate("drone-a").unwrap();
    registry.allocate("drone-b").unwrap();
    assert_eq!(fleet_slots(&registry), vec![1, 2]);
}

#[test]
fn a_hop_counts_registered_drones_and_an_unregistered_sender() {
    // The provisional listen slot is not an aircraft: a lone registered
    // drone on slot 2 still has its hop followed.
    let mut registry = crate::fleet::FleetRegistry::default();
    registry.allocate("drone-a").unwrap();
    registry.allocate("drone-b").unwrap();
    registry.release("drone-a");
    assert_eq!(hop_fleet_size(&registry, 2), 1);
    // An unissued drone hopping from slot 1 beside it is a second aircraft:
    // following it would strand the registered one.
    assert_eq!(hop_fleet_size(&registry, FIRST_DRONE_SLOT), 2);
    // The lone auto-paired drone of an empty registry is followed.
    let empty = crate::fleet::FleetRegistry::default();
    assert_eq!(hop_fleet_size(&empty, FIRST_DRONE_SLOT), 1);
}

#[test]
fn each_slot_decodes_to_its_own_three_ports() {
    // A shared egress would cross two drones' lanes: N H.264 streams on one
    // port is an undecodable mux, and one aux port would blend two vehicles'
    // MAVLink into one ingest.
    let mut seen = std::collections::BTreeSet::new();
    for slot in 1..=ados_link_model::config::FLEET_MAX_SLOTS {
        assert!(seen.insert(video_rx_port(slot)));
        assert!(seen.insert(aux_rx_port(slot)));
        assert!(seen.insert(control_rx_port(slot)));
    }
    assert_eq!(
        seen.len(),
        ados_link_model::config::FLEET_MAX_SLOTS as usize * 3
    );
}

#[test]
fn a_ground_off_the_default_fleet_also_serves_the_default_first_slot() {
    use ados_link_model::config::{link_id, DEFAULT_FLEET_ID, SLOT_GROUND};
    // On the default fleet its own first slot and uplink are already the
    // addresses an unaddressed drone uses: nothing extra runs.
    assert_eq!(provisional_links(DEFAULT_FLEET_ID), None);
    // On any other fleet the ground receives where that drone transmits
    // and transmits where that drone's uplink receivers listen.
    let links = provisional_links(7).expect("fleet 7 serves the default fleet too");
    assert_eq!(links.drone, link_id(DEFAULT_FLEET_ID, FIRST_DRONE_SLOT));
    assert_eq!(links.ground, link_id(DEFAULT_FLEET_ID, SLOT_GROUND));
    assert_ne!(links.drone, link_id(7, FIRST_DRONE_SLOT));
    assert_ne!(links.ground, link_id(7, SLOT_GROUND));
    // Its frames decode onto ports of their own, never a slot's.
    for slot in 0..=ados_link_model::config::FLEET_MAX_SLOTS {
        for port in [
            video_rx_port(slot),
            aux_rx_port(slot),
            control_rx_port(slot),
        ] {
            assert_ne!(port, ados_link_model::config::PROVISIONAL_AUX_RX_PORT);
            assert_ne!(port, ados_link_model::config::PROVISIONAL_CONTROL_RX_PORT);
        }
    }
}
