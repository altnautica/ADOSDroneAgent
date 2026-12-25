//! The fleet link id every plane is keyed to.

use super::*;

#[test]
fn every_builder_emits_the_link_id_immediately_after_the_radio_port() {
    // `-i` must follow the `-p` pair in every builder. Position is not
    // cosmetic here: an arg vector that carries `-p` but drops `-i` silently
    // falls back to wfb-ng's default link_id 0, which every un-keyed process
    // in radio range also uses — the exact FEC-thrash collision the fleet
    // addressing exists to prevent. A positional assertion catches a builder
    // that was extended without threading the id.
    let cfg = WfbConfig::default();
    let key = Path::new("/k");
    let own = link_id(7, 9);
    let up = link_id(7, SLOT_GROUND);
    let cases: [(&str, Vec<String>, u32); 5] = [
        (
            "data_tx",
            data_tx_args("wlan1", &cfg, key, own, EPOCH, RCV_BUF),
            own,
        ),
        ("tx_control", tx_control_args("wlan1", key, own, EPOCH), own),
        ("rx_control", rx_control_args("wlan1", key, up, EPOCH), up),
        ("aux_tx", aux_tx_args("wlan1", &cfg, key, own, EPOCH), own),
        ("aux_rx", aux_rx_args("wlan1", &cfg, key, up, EPOCH), up),
    ];
    for (name, args, want) in cases {
        let p = args
            .iter()
            .position(|x| x == "-p")
            .unwrap_or_else(|| panic!("{name}: no -p"));
        assert_eq!(args[p + 2], "-i", "{name}: -i must follow the -p pair");
        assert_eq!(args[p + 3], want.to_string(), "{name}: wrong link_id");
    }
}

#[test]
fn drone_transmit_and_uplink_receive_carry_different_link_ids() {
    // The asymmetry the whole fleet design rests on: a drone TRANSMITS under
    // its own slot but RECEIVES the ground station's single shared uplink.
    // If the receive side were keyed to the drone's own slot it would listen
    // to a channel_id nobody transmits on and the uplink would go silent;
    // if the transmit side were keyed to slot 0 every drone in the fleet
    // would collide on one channel_id.
    let cfg = WfbConfig::default();
    let key = Path::new("/k");
    let own = link_id(1, 5);
    let up = link_id(1, SLOT_GROUND);
    assert_ne!(own, up);

    let tx = arg_after(&tx_control_args("wlan1", key, own, EPOCH), "-i");
    let rx = arg_after(&rx_control_args("wlan1", key, up, EPOCH), "-i");
    assert_eq!(tx, own.to_string());
    assert_eq!(rx, up.to_string());
    assert_ne!(tx, rx, "control TX and control RX must not share a link_id");

    let aux_tx = arg_after(&aux_tx_args("wlan1", &cfg, key, own, EPOCH), "-i");
    let aux_rx = arg_after(&aux_rx_args("wlan1", &cfg, key, up, EPOCH), "-i");
    assert_ne!(aux_tx, aux_rx, "aux TX and aux RX must not share a link_id");

    // Every receiver — including the one the link block is measured from —
    // is keyed to the uplink. A drone cannot measure its own downlink: one
    // radio in monitor mode does not capture its own injected frames, so a
    // receiver keyed to this drone's own slot would decode nothing at all.
    let stats = arg_after(&rx_control_args("wlan1", key, up, EPOCH), "-i");
    assert_eq!(stats, up.to_string());
    assert_ne!(
        stats,
        own.to_string(),
        "the link-stats receiver must never be keyed to this drone's own slot"
    );
}

#[test]
fn no_two_slots_in_a_fleet_share_a_transmit_channel_id() {
    // Every drone's four planes must land on their own channel_id across the
    // whole 24-slot fleet plus the ground station's uplink pair. Asserted at
    // the argv level (what the process actually receives), not just on the
    // `link_id` helper.
    let cfg = WfbConfig::default();
    let key = Path::new("/k");
    let fleet = 1u16;
    let up = link_id(fleet, SLOT_GROUND);
    let mut seen = std::collections::BTreeSet::new();

    // The ground station's two uplink transmitters (control p1, aux p3).
    assert!(seen.insert(channel_id_of(&tx_control_args("wlan1", key, up, EPOCH))));
    assert!(seen.insert(channel_id_of(&aux_tx_args("wlan1", &cfg, key, up, EPOCH))));

    for slot in 1..=FLEET_MAX_SLOTS {
        let own = link_id(fleet, slot);
        for args in [
            data_tx_args("wlan1", &cfg, key, own, EPOCH, RCV_BUF),
            tx_control_args("wlan1", key, own, EPOCH),
            aux_tx_args("wlan1", &cfg, key, own, EPOCH),
        ] {
            let ch = channel_id_of(&args);
            assert!(seen.insert(ch), "duplicate channel_id {ch} at slot {slot}");
        }
        // Every receiver is keyed to the uplink, so no receiver contributes a
        // transmit channel_id here. A drone's own transmit channel_ids must
        // stay disjoint from the ground station's uplink pair asserted above.
    }
    // 2 ground uplink transmitters + 24 slots x 3 distinct transmit planes.
    assert_eq!(seen.len(), 2 + FLEET_MAX_SLOTS as usize * 3);
}
