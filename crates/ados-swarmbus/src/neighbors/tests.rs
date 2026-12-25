use super::*;
use ados_swarm::status::STATUS_GPS_OK;

/// Bengaluru, so the longitude scaling is exercised at a real non-zero
/// latitude rather than on the equator where `cos(lat)` is 1 and a missing
/// scale factor would pass.
const LAT: f64 = 12.9716;
const LON: f64 = 77.5946;

fn at(slot: u8, lat: f64, lon: f64, alt_m: f64) -> SwarmBeacon {
    SwarmBeacon {
        slot,
        lat: (lat * 1e7) as i32,
        lon: (lon * 1e7) as i32,
        alt_msl_dm: (alt_m * 10.0) as i32,
        status: STATUS_GPS_OK,
        ..SwarmBeacon::default()
    }
}

#[test]
fn a_beacon_is_recorded_and_replaces_the_previous_one_for_its_slot() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    assert!(table.is_empty());
    assert_eq!(
        table.record_next(at(3, LAT, LON, 10.0), Some(-48), t0),
        Recorded::Accepted
    );
    assert_eq!(table.len(), 1);
    assert_eq!(table.counters().beacons_rx, 1);
    assert_eq!(table.get(3).unwrap().rssi_dbm, Some(-48));

    // A second beacon for the same slot updates in place, not alongside.
    assert_eq!(
        table.record_next(at(3, LAT, LON, 20.0), None, t0),
        Recorded::Accepted
    );
    assert_eq!(table.len(), 1);
    assert_eq!(table.counters().beacons_rx, 2);
    assert_eq!(table.get(3).unwrap().beacon.alt_msl_dm, 200);
    assert_eq!(
        table.get(3).unwrap().rssi_dbm,
        None,
        "no stale reading kept"
    );
}

/// The ground slot is never recorded: a ground station is not an aircraft.
#[test]
fn the_ground_slot_is_never_recorded() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(5);
    assert_eq!(
        table.record_next(at(SLOT_GROUND, LAT, LON, 0.0), None, t0),
        Recorded::Ignored
    );
    assert!(table.is_empty());
    assert_eq!(table.counters(), SwarmCounters::default(), "not a fault");
    assert_eq!(
        table.record_next(at(6, LAT, LON, 10.0), None, t0),
        Recorded::Accepted
    );
    assert_eq!(table.len(), 1);
}

/// A peer provisioned with our slot reaches the table (own loopback is
/// filtered by nonce prefix before this point), so two same-slot drones see
/// each other and the conflict is counted and flagged.
#[test]
fn a_peer_on_our_own_slot_is_recorded_as_a_slot_conflict() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(5);
    assert!(!table.slot_conflict(t0));
    assert_eq!(
        table.record_next(at(5, LAT, LON, 10.0), None, t0),
        Recorded::OwnSlotConflict
    );
    assert!(table.get(5).is_some(), "separation must see it");
    assert!(table.slot_conflict(t0));
    assert_eq!(table.counters().beacons_slot_conflict, 1);
    assert_eq!(table.counters().beacons_rx, 1);
    // Once it ages out the flag clears on its own.
    assert!(!table.slot_conflict(t0 + NEIGHBOR_STALE));
    // A ground station never reports one.
    assert!(!NeighborTable::new(SLOT_GROUND).slot_conflict(t0));
}

/// A captured beacon re-injected later must not refresh the entry. Before the
/// replay window a replay overwrote the slot as just received, so a departed
/// aircraft stayed on the table on its old track.
#[test]
fn a_replayed_beacon_is_refused_and_counted() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    let run = |counter| SenderNonce {
        prefix: [0x11; 8],
        counter,
    };
    assert_eq!(
        table.record(at(3, LAT, LON, 10.0), run(7), None, t0),
        Recorded::Accepted
    );
    let later = t0 + Duration::from_secs(1);
    assert_eq!(
        table.record(at(3, LAT, LON, 10.0), run(7), None, later),
        Recorded::Replayed
    );
    assert_eq!(table.get(3).unwrap().received_at, t0, "not refreshed");
    assert_eq!(table.counters().beacons_replayed, 1);
    assert_eq!(table.counters().beacons_rx, 1);

    // The replay keeps failing after the slot went stale and was pruned.
    let gone = t0 + NEIGHBOR_STALE;
    assert_eq!(table.prune(gone), 1);
    assert_eq!(
        table.record(at(3, LAT, LON, 10.0), run(7), None, gone),
        Recorded::Replayed
    );
    assert!(table.is_empty());

    // A restarted sender (new prefix) is accepted on the quiet slot, and its
    // earlier run is refused from then on.
    let restarted = SenderNonce {
        prefix: [0x22; 8],
        counter: 0,
    };
    assert_eq!(
        table.record(at(3, LAT, LON, 10.0), restarted, None, gone),
        Recorded::Accepted
    );
    assert_eq!(
        table.record(at(3, LAT, LON, 10.0), run(8), None, gone),
        Recorded::Replayed
    );
}

/// Two peers provisioned with one slot: the first heard keeps it and the
/// second is counted, rather than the row flipping between two positions.
#[test]
fn a_second_live_sender_on_a_peers_slot_is_counted_not_recorded() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    let a = SenderNonce {
        prefix: [0xAA; 8],
        counter: 0,
    };
    let b = SenderNonce {
        prefix: [0xBB; 8],
        counter: 0,
    };
    table.record(at(4, LAT, LON, 10.0), a, None, t0);
    assert_eq!(
        table.record(at(4, LAT, LON, 99.0), b, None, t0),
        Recorded::SecondSender
    );
    assert_eq!(table.get(4).unwrap().beacon.alt_msl_dm, 100);
    assert_eq!(table.counters().beacons_slot_conflict, 1);
    assert_eq!(table.counters().beacons_replayed, 0);
}

/// A misprovisioned slot is carried, not hidden: the operator must be able to
/// see the exact misconfiguration that causes the FEC thrash.
#[test]
fn an_out_of_range_slot_is_carried_and_flagged_rather_than_dropped() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    assert_eq!(
        table.record_next(at(200, LAT, LON, 10.0), None, t0),
        Recorded::Accepted
    );
    assert!(table.get(200).is_some());
}

#[test]
fn the_table_is_capped_but_an_existing_slot_still_updates() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(0);
    for slot in 1..=MAX_NEIGHBORS as u8 {
        assert_eq!(
            table.record_next(at(slot, LAT, LON, 1.0), None, t0),
            Recorded::Accepted
        );
    }
    assert_eq!(table.len(), MAX_NEIGHBORS);
    // A new slot beyond the cap is refused...
    assert_eq!(
        table.record_next(at(200, LAT, LON, 1.0), None, t0),
        Recorded::Ignored
    );
    assert_eq!(table.len(), MAX_NEIGHBORS);
    // ...but a slot already in the table still updates, so a full table can
    // never freeze the positions it already tracks.
    assert_eq!(
        table.record_next(at(1, LAT, LON, 99.0), None, t0),
        Recorded::Accepted
    );
    assert_eq!(table.get(1).unwrap().beacon.alt_msl_dm, 990);
}

/// The staleness boundary is exact: at `NEIGHBOR_STALE` the entry goes, one
/// millisecond earlier it stays. An off-by-one here either drops a live
/// aircraft the separation layer must avoid, or keeps a dead one forever.
#[test]
fn prune_drops_a_neighbour_at_the_stale_boundary_and_counts_it() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    table.record_next(at(2, LAT, LON, 10.0), None, t0);
    table.record_next(at(3, LAT, LON, 10.0), None, t0 + Duration::from_secs(2));

    // Just before the boundary nothing is dropped.
    assert_eq!(
        table.prune(t0 + NEIGHBOR_STALE - Duration::from_millis(1)),
        0
    );
    assert_eq!(table.len(), 2);
    assert_eq!(table.counters().beacons_stale_dropped, 0);

    // Exactly at it, slot 2 goes and slot 3 (2 s newer) stays.
    assert_eq!(table.prune(t0 + NEIGHBOR_STALE), 1);
    assert_eq!(table.len(), 1);
    assert!(table.get(2).is_none());
    assert!(table.get(3).is_some());
    assert_eq!(table.counters().beacons_stale_dropped, 1);

    // The counter accumulates across calls rather than being a snapshot.
    assert_eq!(table.prune(t0 + Duration::from_secs(10)), 1);
    assert_eq!(table.counters().beacons_stale_dropped, 2);
    assert!(table.is_empty());
    // Pruning an empty table is a no-op, not a phantom drop.
    assert_eq!(table.prune(t0 + Duration::from_secs(20)), 0);
    assert_eq!(table.counters().beacons_stale_dropped, 2);
}

/// An aircraft that was flying does not disappear with its radio. It stays,
/// marked by its age, until it is heard again, left out of a newer directive,
/// or far too old.
#[test]
fn a_silent_airborne_neighbour_stays_as_a_ghost_until_it_is_accounted_for() {
    let t0 = Instant::now();
    let flying = |slot: u8| SwarmBeacon {
        airborne: true,
        ..at(slot, LAT, LON, 30.0)
    };
    let mut table = NeighborTable::new(1);
    for slot in [2, 3] {
        table.record_next(flying(slot), None, t0);
    }
    let later = t0 + Duration::from_secs(20);
    assert_eq!(table.prune(later), 0);
    assert!(table.get(2).unwrap().is_stale(later));

    // Heard again, landed: an ordinary neighbour that then ages out.
    table.record_next(at(2, LAT, LON, 0.0), None, later);
    assert_eq!(table.prune(later + NEIGHBOR_STALE), 1);
    assert!(table.get(2).is_none() && table.get(3).is_some());

    // Sent on without slot 3, the operator has accounted for it.
    let directive = Directive {
        mode: ados_swarm::SwarmMode::Hold,
        formation: ados_swarm::FormationName::Line,
        spacing_m: 10.0,
        goal: None,
        slots: [1u8, 3].into_iter().collect(),
    };
    let ttl = Duration::from_secs(60);
    table.direct(directive, ttl, 0, later).unwrap();
    assert!(table.get(3).is_some(), "named, so still kept clear of");
    let without = Directive {
        slots: [1u8].into_iter().collect(),
        ..directive
    };
    table.direct(without, ttl, 0, later).unwrap();
    assert!(table.get(3).is_none());

    table.record_next(flying(4), None, later);
    assert_eq!(table.prune(later + ados_swarm::GHOST_TTL), 1);
}

/// Orders are issued above every epoch heard, sent while a live peer is
/// behind, and never under the cold-start key.
#[test]
fn orders_outrank_what_was_heard_and_are_sent_while_a_peer_is_behind() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(0);
    let beacon = |epoch, stop_latched| SwarmBeacon {
        epoch,
        stop_latched,
        ..at(2, LAT, LON, 10.0)
    };
    table.record_next(beacon(70, false), None, t0);
    assert_eq!(table.latch(true, 0, t0), 71);
    assert_eq!(table.orders_due(t0), None, "nobody could trust it");
    table.set_fleet_key_bound(true);
    assert!(table.orders_due(t0).is_some_and(|o| o.stopped));

    let quiet = t0 + crate::orders::RESEND_FOR;
    table.record_next(beacon(70, false), None, quiet);
    assert!(table.orders_due(quiet).is_some(), "slot 2 has not taken it");
    table.record_next(beacon(71, true), None, quiet);
    assert_eq!(table.orders_due(quiet), None);
    // A peer that is behind but no longer heard is not called after.
    table.record_next(beacon(70, false), None, quiet);
    assert_eq!(table.orders_due(quiet + NEIGHBOR_STALE), None);
}

#[test]
fn a_slots_return_height_outlives_its_beacons() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(0);
    assert_eq!(table.return_alt_m(2), None);
    let b = SwarmBeacon {
        return_alt_dm: Some(350),
        ..at(2, LAT, LON, 0.0)
    };
    table.record_next(b, None, t0);
    table.record_next(at(2, LAT, LON, 0.0), None, t0);
    table.prune(t0 + NEIGHBOR_STALE);
    assert!(table.is_empty());
    assert_eq!(table.return_alt_m(2), Some(35.0));
}

#[test]
fn counters_are_independent_and_only_ever_advance() {
    let mut table = NeighborTable::new(1);
    assert_eq!(table.counters(), SwarmCounters::default());
    table.record_tx();
    table.record_bad_magic();
    table.record_bad_magic();
    table.record_bad_tag();
    let c = table.counters();
    assert_eq!(c.beacons_tx, 1);
    assert_eq!(c.beacons_bad_magic, 2);
    assert_eq!(c.beacons_bad_tag, 1);
    assert_eq!(c.beacons_rx, 0, "a rejected frame is not a receipt");
    assert_eq!(c.beacons_stale_dropped, 0);
}

#[test]
fn iteration_is_slot_ordered_regardless_of_arrival_order() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    for slot in [9u8, 2, 24, 5] {
        table.record_next(at(slot, LAT, LON, 0.0), None, t0);
    }
    let slots: Vec<u8> = table.iter().map(|(s, _)| *s).collect();
    assert_eq!(slots, vec![2, 5, 9, 24]);
}

#[test]
fn neighbour_age_is_monotonic_and_never_underflows() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    table.record_next(at(2, LAT, LON, 0.0), None, t0 + Duration::from_secs(5));
    let n = table.get(2).unwrap();
    // A `now` earlier than the receipt saturates to zero rather than panicking
    // on the Duration subtraction.
    assert_eq!(n.age(t0), Duration::ZERO);
    assert!(!n.is_stale(t0));
    assert_eq!(n.age(t0 + Duration::from_secs(6)), Duration::from_secs(1));
}
