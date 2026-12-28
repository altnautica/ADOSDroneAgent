use super::*;
use crate::beacon::SwarmBeacon;
use ados_link_model::swarm_feed::{
    empty_payload, normalise_payload, COUNTER_KEYS, NEIGHBOR_KEYS, PAYLOAD_KEYS, SLOT_KEYS,
};
use ados_swarm::ModePrecedence;
use ados_swarm::{STATUS_ARMED, STATUS_FULL_VIDEO, STATUS_GPS_OK, STATUS_GUIDED};
use serde_json::{json, Map};
use std::time::Duration;

/// Assert a value carries exactly `keys` and nothing else — so an ADDED key
/// fails too. A silently-added key is how a published contract rots.
fn assert_exact_keys(v: &Value, keys: &[&str], what: &str) {
    let obj: &Map<String, Value> = v.as_object().unwrap_or_else(|| panic!("{what} object"));
    let got: std::collections::BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let want: std::collections::BTreeSet<&str> = keys.iter().copied().collect();
    assert_eq!(got, want, "{what} key set drifted from the contract");
}

fn table_with_one(now: Instant) -> NeighborTable {
    let mut t = NeighborTable::new(0);
    t.record_next(
        SwarmBeacon {
            slot: 3,
            seq_ms: 41234,
            lat: 129_716_000,
            lon: 775_946_000,
            alt_msl_dm: 9_025,
            vx_cms: 120,
            vy_cms: -40,
            vz_cms: 0,
            status: STATUS_ARMED | STATUS_GUIDED | STATUS_GPS_OK,
            airborne: true,
            behaviour: ados_swarm::SwarmMode::Formation,
            table_hash: 77,
            epoch: 5,
            stop_latched: false,
            return_alt_dm: Some(400),
        },
        Some(-48),
        now,
    );
    t
}

fn ids() -> BTreeMap<u8, String> {
    BTreeMap::from([(3u8, "ados-abc123".to_string())])
}

/// The exact published body, value for value. Mission
/// Control's store is typed against this, so a drift here breaks the operator's
/// fleet view with no compile error anywhere.
#[test]
fn the_payload_matches_the_published_contract_value_for_value() {
    let t0 = Instant::now();
    let table = table_with_one(t0);
    let got = neighbors_payload(1, &table, &ids(), t0 + Duration::from_millis(420));
    assert_eq!(
        got,
        json!({
            "fleet_id": 1,
            "slot": 0,
            "sender_id": null,
            "slot_conflict": false,
            "fleet_key_bound": false,
            "swarm_stop": {"latched": false, "epoch": 0},
            "directive": null,
            "own": null,
            "neighbors": [{
                "slot": 3,
                "device_id": "ados-abc123",
                "seq_ms": 41234,
                "lat": 12.9716,
                "lon": 77.5946,
                "alt_msl_m": 902.5,
                "vx_ms": 1.2,
                "vy_ms": -0.4,
                "vz_ms": 0.0,
                "heading_deg": 341.565051177078,
                "armed": true,
                "airborne": true,
                "guided": true,
                "emergency": false,
                "gps_ok": true,
                "full_video": false,
                "mode_precedence": "hold",
                "behaviour": "formation",
                "table_hash": 77,
                "stop_latched": false,
                "stop_epoch": 5,
                "return_alt_m": 40.0,
                "ghost": false,
                "age_ms": 420,
                "rssi_dbm": -48,
                "sender_id": "0303030303030303",
            }],
            "counters": {
                "beacons_tx": 0,
                "beacons_rx": 1,
                "beacons_bad_magic": 0,
                "beacons_bad_tag": 0,
                "beacons_replayed": 0,
                "beacons_slot_conflict": 0,
                "beacons_stale_dropped": 0,
                "neighbors_now": 1,
                "ghosts_now": 0,
            },
            "slots": [{"slot": 3, "device_id": "ados-abc123", "return_alt_m": 40.0}],
            "radio": {"open": false, "iface": null},
        })
    );
}

/// A beacon without a GPS fix carries the placeholder 0°/0° position. It must
/// be published as null, or a map plots the drone at Null Island and zooms out
/// to fit it; the condition bits beside it are still live readings.
#[test]
fn a_no_fix_beacon_publishes_a_null_position_not_null_island() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(0);
    table.record_next(
        SwarmBeacon {
            slot: 5,
            status: STATUS_ARMED,
            ..SwarmBeacon::default()
        },
        Some(-60),
        t0,
    );
    let row = &neighbors_payload(1, &table, &BTreeMap::new(), t0)["neighbors"][0];
    for k in [
        "lat",
        "lon",
        "alt_msl_m",
        "vx_ms",
        "vy_ms",
        "vz_ms",
        "heading_deg",
    ] {
        assert_eq!(row[k], Value::Null, "{k} of a no-fix beacon");
        assert!(
            row.as_object().unwrap().contains_key(k),
            "{k} stays present"
        );
    }
    assert_eq!(row["gps_ok"], json!(false));
    assert_eq!(row["armed"], json!(true));
    assert_eq!(row["rssi_dbm"], json!(-60));
}

/// The radio block follows the supervisor: open on an interface, then closed
/// again when the radio goes away.
#[test]
fn the_radio_block_reports_whether_the_bus_can_hear() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(0);
    let radio = |t: &NeighborTable| neighbors_payload(1, t, &BTreeMap::new(), t0)["radio"].clone();
    assert_eq!(radio(&table), json!({"open": false, "iface": null}));
    table.set_radio_iface(Some("wlan1".to_string()));
    assert_eq!(radio(&table), json!({"open": true, "iface": "wlan1"}));
    table.set_radio_iface(None);
    assert_eq!(radio(&table), json!({"open": false, "iface": null}));
}

/// The key sets are pinned as sets, so an ADDED key fails too — a consumer
/// asserting an exact shape would break on one, and a silently-added key is how
/// a contract rots.
#[test]
fn the_key_sets_are_exactly_the_contract_and_carry_nothing_extra() {
    let t0 = Instant::now();
    let payload = neighbors_payload(1, &table_with_one(t0), &ids(), t0);
    assert_exact_keys(&payload, &PAYLOAD_KEYS, "payload");
    assert_exact_keys(&payload["neighbors"][0], &NEIGHBOR_KEYS, "neighbor row");
    assert_exact_keys(&payload["counters"], &COUNTER_KEYS, "counters");
    assert_exact_keys(&payload["slots"][0], &SLOT_KEYS, "slot row");
}

/// This node's own bus identity is published once the radio half has recorded
/// it, in the same encoding as a neighbour row's, so a consumer comparing the
/// two compares like with like.
#[test]
fn the_own_sender_id_is_published_in_the_row_encoding() {
    let t0 = Instant::now();
    let mut table = table_with_one(t0);
    table.set_own_sender([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0xff]);
    let p = neighbors_payload(1, &table, &ids(), t0);
    assert_eq!(p["sender_id"], json!("00112233445566ff"));
    assert_eq!(p["neighbors"][0]["sender_id"], json!("0303030303030303"));
}

/// A missing reading must be `null`. A fabricated `-100 dBm` or `""` would
/// render as a real measurement in the operator's signal and name columns.
#[test]
fn an_unknown_signal_or_identity_is_null_not_a_plausible_value() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    table.record_next(
        SwarmBeacon {
            slot: 4,
            ..SwarmBeacon::default()
        },
        None,
        t0,
    );
    let row = &neighbors_payload(1, &table, &BTreeMap::new(), t0)["neighbors"][0];
    assert_eq!(row["rssi_dbm"], Value::Null);
    assert_eq!(row["device_id"], Value::Null);
    // Present-but-null is not the same as absent; the keys must still be there.
    assert!(row.as_object().unwrap().contains_key("rssi_dbm"));
    assert!(row.as_object().unwrap().contains_key("device_id"));
}

#[test]
fn rows_are_slot_ordered_and_neighbors_now_matches_the_array() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(1);
    for slot in [9u8, 2, 24, 5] {
        table.record_next(
            SwarmBeacon {
                slot,
                ..SwarmBeacon::default()
            },
            None,
            t0,
        );
    }
    let p = neighbors_payload(1, &table, &BTreeMap::new(), t0);
    let slots: Vec<u64> = p["neighbors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["slot"].as_u64().unwrap())
        .collect();
    assert_eq!(slots, vec![2, 5, 9, 24]);
    assert_eq!(p["counters"]["neighbors_now"], json!(4));
    assert_eq!(p["neighbors"].as_array().unwrap().len(), 4);
}

/// `age_ms` is what the operator surface renders as beacon age and what it
/// times its own staleness fade against, so it must track elapsed time rather
/// than being a constant or the beacon's own `seq_ms`.
#[test]
fn age_ms_tracks_elapsed_time_since_receipt() {
    let t0 = Instant::now();
    let table = table_with_one(t0);
    for ms in [0u64, 1, 499, 1500, 4000] {
        let p = neighbors_payload(1, &table, &ids(), t0 + Duration::from_millis(ms));
        assert_eq!(p["neighbors"][0]["age_ms"], json!(ms));
    }
    // And it is not the beacon's sequence counter.
    let p = neighbors_payload(1, &table, &ids(), t0);
    assert_eq!(p["neighbors"][0]["age_ms"], json!(0));
    assert_eq!(p["neighbors"][0]["seq_ms"], json!(41234));
}

/// Every precedence level must serialize to its published spelling, because
/// Mission Control types the field as a closed union.
#[test]
fn every_precedence_level_serializes_to_its_published_spelling() {
    let t0 = Instant::now();
    for level in ModePrecedence::ARBITRATION_ORDER {
        let mut table = NeighborTable::new(1);
        let mut b = SwarmBeacon {
            slot: 2,
            ..SwarmBeacon::default()
        };
        b.set_precedence(level);
        table.record_next(b, None, t0);
        let p = neighbors_payload(1, &table, &BTreeMap::new(), t0);
        assert_eq!(
            p["neighbors"][0]["mode_precedence"],
            json!(level.as_wire()),
            "{level:?}"
        );
    }
}

#[test]
fn each_status_bit_surfaces_as_its_own_boolean() {
    let t0 = Instant::now();
    let row_for = |status: u8| {
        let mut table = NeighborTable::new(1);
        table.record_next(
            SwarmBeacon {
                slot: 2,
                status,
                ..SwarmBeacon::default()
            },
            None,
            t0,
        );
        neighbors_payload(1, &table, &BTreeMap::new(), t0)["neighbors"][0].clone()
    };
    let full = row_for(STATUS_FULL_VIDEO);
    assert_eq!(full["full_video"], json!(true));
    assert_eq!(full["armed"], json!(false));
    assert_eq!(full["guided"], json!(false));
    assert_eq!(full["gps_ok"], json!(false));
    assert_eq!(full["emergency"], json!(false));
    let armed = row_for(STATUS_ARMED);
    assert_eq!(armed["armed"], json!(true));
    assert_eq!(armed["full_video"], json!(false));
}

/// The degraded body must be honest about not knowing the fleet identity, and
/// must still carry every key the consumer's type requires.
#[test]
fn the_degraded_body_is_null_identified_and_structurally_complete() {
    let p = empty_payload();
    assert_eq!(p["fleet_id"], Value::Null, "a guessed fleet id is a lie");
    assert_eq!(p["slot"], Value::Null);
    assert_eq!(p["slot_conflict"], Value::Null, "no bus has looked");
    assert_eq!(p["fleet_key_bound"], Value::Null, "no bus has said");
    assert_eq!(p["swarm_stop"], Value::Null, "nor whether it is stopped");
    assert_eq!(p["neighbors"], json!([]));
    assert_eq!(p["slots"], json!([]));
    assert_exact_keys(&p, &PAYLOAD_KEYS, "payload");
    assert_exact_keys(&p["counters"], &COUNTER_KEYS, "counters");
    for k in COUNTER_KEYS {
        assert_eq!(p["counters"][k], json!(0), "{k} must be zero, not absent");
    }
}

/// Version skew in either direction must still produce the contract shape: a
/// producer that omits a key gets the degraded default, and one that adds an
/// unknown key does not smuggle it through.
#[test]
fn normalise_fills_omitted_keys_and_drops_unknown_ones() {
    // Nothing published at all.
    assert_eq!(normalise_payload(None), empty_payload());
    assert_eq!(normalise_payload(Some(&json!("garbage"))), empty_payload());
    assert_eq!(normalise_payload(Some(&json!([]))), empty_payload());

    // A producer that carries only some keys, plus one we do not know.
    let partial = json!({
        "fleet_id": 7,
        "neighbors": [{"slot": 2}],
        "counters": {"beacons_rx": 9},
        "surprise": true,
    });
    let got = normalise_payload(Some(&partial));
    assert_eq!(got["fleet_id"], json!(7), "carried through");
    assert_eq!(got["slot"], Value::Null, "omitted, so degraded");
    assert_eq!(got["neighbors"], json!([{"slot": 2}]));
    assert_eq!(got["slots"], json!([]), "omitted, so degraded");
    assert_eq!(got["counters"]["beacons_rx"], json!(9));
    assert_eq!(got["counters"]["beacons_tx"], json!(0), "filled");
    assert_exact_keys(&got["counters"], &COUNTER_KEYS, "counters");
    assert_exact_keys(&got, &PAYLOAD_KEYS, "payload");

    // A complete payload passes through byte-identically.
    let t0 = Instant::now();
    let full = neighbors_payload(1, &table_with_one(t0), &ids(), t0);
    assert_eq!(normalise_payload(Some(&full)), full);
}

#[test]
fn the_socket_frame_is_one_newline_terminated_json_line() {
    let t0 = Instant::now();
    let payload = neighbors_payload(1, &table_with_one(t0), &ids(), t0);
    let line = encode_line(&payload);
    assert_eq!(*line.last().unwrap(), b'\n');
    assert_eq!(
        line.iter().filter(|b| **b == b'\n').count(),
        1,
        "exactly one newline, or the reader mis-frames"
    );
    let decoded: Value = serde_json::from_slice(&line[..line.len() - 1]).unwrap();
    assert_eq!(decoded, payload);
}

/// A slot the fleet registered but has not heard from must still appear in
/// `slots` — that is the entire point of the key — while `neighbors` carries
/// only slots this node has actually heard a beacon from.
#[test]
fn a_registered_slot_with_no_beacon_appears_in_slots_but_not_neighbors() {
    let t0 = Instant::now();
    let device_ids = BTreeMap::from([
        (3u8, "ados-abc123".to_string()),
        (9u8, "ados-def456".to_string()),
    ]);
    let table = table_with_one(t0); // only slot 3 has ever beaconed
    let payload = neighbors_payload(1, &table, &device_ids, t0);
    assert_eq!(payload["slots"].as_array().unwrap().len(), 2);
    assert_eq!(payload["neighbors"].as_array().unwrap().len(), 1);
}

/// The orders held are published with the time a directive has left, so a
/// reader never needs this node's clock.
#[test]
fn the_orders_in_force_are_published_with_their_time_left() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(0);
    let directive = ados_swarm::Directive {
        mode: ados_swarm::SwarmMode::Flocking,
        formation: ados_swarm::FormationName::Line,
        spacing_m: 10.0,
        goal: Some(ados_swarm::GeoPoint {
            lat_deg: 12.5,
            lon_deg: 77.5,
            alt_msl_m: 905.0,
        }),
        slots: [2u8, 5].into_iter().collect(),
    };
    let epoch = table
        .direct(directive, Duration::from_secs(60), 100, t0)
        .expect("not stopped");
    let at = |t: &NeighborTable, s: u64| {
        neighbors_payload(1, t, &BTreeMap::new(), t0 + Duration::from_secs(s))
    };
    assert_eq!(
        at(&table, 10)["directive"],
        json!({
            "epoch": epoch,
            "mode": "flocking",
            "formation": "line",
            "spacing_m": 10.0,
            "goal": {"lat": 12.5, "lon": 77.5, "alt_msl_m": 905.0},
            "slots": [2, 5],
            "expires_in_ms": 50_000,
        })
    );
    assert_eq!(at(&table, 60)["directive"], Value::Null);
    let stop = table.latch(true, 0, t0);
    let p = at(&table, 10);
    assert_eq!(p["directive"], Value::Null);
    assert_eq!(p["swarm_stop"], json!({"latched": true, "epoch": stop}));
}

/// The control loop reads the published bytes back to the same record.
#[test]
fn the_published_line_reads_back_as_the_shared_record() {
    let t0 = Instant::now();
    let mut table = table_with_one(t0);
    table.set_fleet_key_bound(true);
    let line = encode_line(&neighbors_payload(1, &table, &ids(), t0));
    let back: SwarmTable = serde_json::from_slice(&line).unwrap();
    let mut fixes = Vec::new();
    back.fixes(Duration::ZERO, &mut fixes);
    assert_eq!(fixes.len(), 1);
    assert_eq!((fixes[0].slot, fixes[0].table_hash), (3, 77));
    assert!((fixes[0].alt_msl_m - 902.5).abs() < 1e-9);
}

#[test]
fn a_ghost_is_listed_and_counted_apart_from_whoever_is_heard() {
    let t0 = Instant::now();
    let table = table_with_one(t0);
    let p = neighbors_payload(1, &table, &ids(), t0 + ados_swarm::NEIGHBOR_STALE);
    assert_eq!(p["neighbors"][0]["ghost"], json!(true));
    assert_eq!(p["neighbors"][0]["age_ms"], json!(3000));
    assert_eq!(p["counters"]["neighbors_now"], json!(0));
    assert_eq!(p["counters"]["ghosts_now"], json!(1));
}

/// A drone whose slot another node is beaconing says so at the top of its
/// payload, so the operator sees the misprovisioning rather than one row
/// flipping between two aircraft.
#[test]
fn a_peer_on_our_slot_raises_the_slot_conflict_flag() {
    let t0 = Instant::now();
    let mut table = NeighborTable::new(4);
    assert_eq!(
        neighbors_payload(1, &table, &BTreeMap::new(), t0)["slot_conflict"],
        json!(false)
    );
    table.record_next(
        SwarmBeacon {
            slot: 4,
            ..SwarmBeacon::default()
        },
        None,
        t0,
    );
    let p = neighbors_payload(1, &table, &BTreeMap::new(), t0);
    assert_eq!(p["slot_conflict"], json!(true));
    assert_eq!(p["counters"]["beacons_slot_conflict"], json!(1));
    assert_eq!(p["neighbors"][0]["slot"], json!(4), "the peer is listed");
}

/// The degraded and normalised paths must default `slots` to an empty array,
/// same as every other array-shaped key.
#[test]
fn slots_defaults_to_empty_when_no_registry_is_known() {
    assert_eq!(empty_payload()["slots"], json!([]));
    assert_eq!(normalise_payload(None)["slots"], json!([]));
}
