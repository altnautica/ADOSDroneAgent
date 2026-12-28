use super::*;
use crate::geo::GeoOrigin;
use crate::{GHOST_TTL, NEIGHBOR_STALE};
use serde_json::{json, Value};

fn neighbor() -> SwarmNeighbor {
    SwarmNeighbor {
        slot: 3,
        device_id: None,
        seq_ms: 1234,
        lat: Some(12.9716),
        lon: Some(77.5946),
        alt_msl_m: Some(900.0),
        vx_ms: Some(2.0),
        vy_ms: Some(0.0),
        vz_ms: Some(1.0),
        heading_deg: Some(0.0),
        armed: true,
        airborne: true,
        guided: true,
        emergency: false,
        gps_ok: true,
        full_video: false,
        mode_precedence: ModePrecedence::Formation,
        behaviour: SwarmMode::Formation,
        table_hash: Some(77),
        stop_latched: false,
        stop_epoch: 5,
        return_alt_m: Some(40.0),
        ghost: false,
        age_ms: 0,
        rssi_dbm: Some(-48),
        sender_id: "0000000000000020".into(),
    }
}

fn table(neighbors: Vec<SwarmNeighbor>) -> SwarmTable {
    SwarmTable {
        fleet_key_bound: Some(true),
        neighbors,
        ..SwarmTable::default()
    }
}

fn fixes(t: &SwarmTable, held: Duration) -> Vec<NeighborFix> {
    let mut out = Vec::new();
    t.fixes(held, &mut out);
    out
}

#[test]
fn a_row_becomes_a_fix_with_its_flags_and_membership() {
    let out = fixes(&table(vec![neighbor()]), Duration::ZERO);
    assert_eq!(out.len(), 1);
    let f = out[0];
    assert_eq!((f.slot, f.alt_msl_m, f.vd), (3, 900.0, 1.0));
    assert_eq!(f.status & STATUS_ARMED, STATUS_ARMED);
    assert_eq!(f.status & STATUS_EMERGENCY, 0);
    assert_eq!(
        ModePrecedence::from_status_bits(f.status),
        ModePrecedence::Formation
    );
    assert!(f.airborne);
    assert_eq!((f.behaviour, f.table_hash), (SwarmMode::Formation, 77));
}

/// The loop runs five times as often as the bus publishes, so the time since the
/// table arrived is part of a row's age, for prediction and for expiry.
#[test]
fn the_time_the_table_was_held_ages_every_row() {
    let mut n = neighbor();
    n.age_ms = 200;
    let t = table(vec![n]);
    let origin = GeoOrigin::new(12.9716, 77.5946, 900.0);
    let at = |held: u64| {
        fixes(&t, Duration::from_millis(held))[0]
            .predict(&origin)
            .pos
    };
    assert!((at(0).n - 0.4).abs() < 1e-3);
    assert!((at(300).n - 1.0).abs() < 1e-3);
    assert!((at(300).d - 0.5).abs() < 1e-3, "descending is positive");
}

#[test]
fn a_silent_row_lives_on_as_a_ghost_only_if_it_was_flying() {
    let mut parked = neighbor();
    parked.airborne = false;
    let t = table(vec![neighbor(), parked]);
    let just = NEIGHBOR_STALE - Duration::from_millis(1);
    assert_eq!(fixes(&t, just).len(), 2);
    let after = fixes(&t, NEIGHBOR_STALE);
    assert_eq!(after.len(), 1);
    let origin = GeoOrigin::new(12.9716, 77.5946, 900.0);
    let ghost = after[0].predict(&origin);
    assert!(ghost.is_ghost());
    // Held where three seconds of its last velocity put it.
    let later = fixes(&t, Duration::from_secs(60))[0].predict(&origin);
    assert!((ghost.pos.n - 6.0).abs() < 1e-3 && (later.pos.n - 6.0).abs() < 1e-3);
    assert!(later.uncertainty_m() > ghost.uncertainty_m());
    assert!(fixes(&t, GHOST_TTL).is_empty());
}

#[test]
fn a_table_not_authenticated_under_a_bound_key_moves_nobody() {
    for bound in [None, Some(false)] {
        let mut t = table(vec![neighbor()]);
        t.fleet_key_bound = bound;
        t.directive = Some(go(60_000));
        assert!(fixes(&t, Duration::ZERO).is_empty(), "{bound:?}");
        assert_eq!(t.orders(Duration::ZERO).directive, None, "{bound:?}");
    }
}

#[test]
fn a_row_without_a_measured_position_is_no_neighbour_at_the_equator() {
    type Spoil = fn(&mut SwarmNeighbor);
    let spoilt: [(&str, Spoil); 8] = [
        ("no latitude", |n| n.lat = None),
        ("no longitude", |n| n.lon = None),
        ("no altitude", |n| n.alt_msl_m = None),
        ("fix bit clear", |n| n.gps_ok = false),
        ("placeholder under a raised fix bit", |n| {
            (n.lat, n.lon) = (Some(0.0), Some(0.0));
        }),
        ("latitude out of range", |n| n.lat = Some(91.0)),
        ("longitude out of range", |n| n.lon = Some(-181.0)),
        ("altitude not a number", |n| n.alt_msl_m = Some(f64::NAN)),
    ];
    for (what, spoil) in spoilt {
        let mut n = neighbor();
        spoil(&mut n);
        assert!(fixes(&table(vec![n]), Duration::ZERO).is_empty(), "{what}");
    }
    // An unreported velocity is different: the position is still known.
    let mut n = neighbor();
    (n.vx_ms, n.vy_ms, n.vz_ms) = (None, None, None);
    let out = fixes(&table(vec![n]), Duration::ZERO);
    assert_eq!((out[0].vn, out[0].ve, out[0].vd), (0.0, 0.0, 0.0));
}

/// Two drones provisioned into one slot each see the other's id from the
/// opposite side, so exactly one of them climbs.
#[test]
fn a_same_slot_pair_reads_opposite_sender_orders() {
    let seen_by = |own: &str, peer: &str| {
        let mut n = neighbor();
        n.sender_id = peer.into();
        let mut t = table(vec![n]);
        t.sender_id = Some(own.into());
        fixes(&t, Duration::ZERO)[0].sender_order
    };
    let (a, b) = ("0000000000000010", "0000000000000020");
    assert_eq!(seen_by(a, b), Ordering::Less);
    assert_eq!(seen_by(b, a), Ordering::Greater);
    assert_eq!(seen_by("", b), Ordering::Equal, "unknown, never a guess");
}

fn go(expires_in_ms: u64) -> SwarmDirective {
    SwarmDirective {
        epoch: 9,
        mode: SwarmMode::Formation,
        formation: FormationName::Wedge,
        spacing_m: 12.0,
        goal: None,
        slots: vec![1, 2],
        expires_in_ms,
    }
}

#[test]
fn a_directive_ends_with_its_time_or_the_bus_and_a_stop_with_neither() {
    let mut t = table(Vec::new());
    t.directive = Some(go(2_000));
    let (epoch, d) = t.orders(Duration::ZERO).directive.expect("in force");
    assert_eq!((epoch, d.formation), (9, FormationName::Wedge));
    assert!(d.slots.contains(2) && !d.slots.contains(3));
    assert!(t.orders(Duration::from_millis(1_999)).directive.is_some());
    assert!(t.orders(Duration::from_millis(2_000)).directive.is_none());
    t.directive = Some(go(600_000));
    assert!(t.orders(NEIGHBOR_STALE).directive.is_none(), "the bus died");

    t.swarm_stop = Some(SwarmStop {
        latched: true,
        epoch: 10,
    });
    let stopped = OrdersInForce {
        stopped: true,
        directive: None,
    };
    assert_eq!(t.orders(Duration::ZERO), stopped);
    assert_eq!(t.orders(Duration::from_secs(900)), stopped);
}

#[test]
fn the_table_reads_back_from_its_own_json_and_from_an_empty_object() {
    let mut t = table(vec![neighbor()]);
    t.directive = Some(SwarmDirective {
        goal: Some(GeoPoint {
            lat_deg: 12.5,
            lon_deg: 77.5,
            alt_msl_m: 905.0,
        }),
        ..go(1_000)
    });
    let wire = serde_json::to_value(&t).unwrap();
    assert_eq!(
        wire["directive"]["goal"],
        json!({"lat": 12.5, "lon": 77.5, "alt_msl_m": 905.0})
    );
    assert_eq!(wire["directive"]["formation"], json!("wedge"));
    let row = &wire["neighbors"][0];
    assert_eq!(row["behaviour"], json!("formation"));
    assert_eq!(serde_json::from_value::<SwarmTable>(wire).unwrap(), t);
    assert_eq!(
        serde_json::from_value::<SwarmTable>(json!({})).unwrap(),
        SwarmTable::default()
    );
    for level in ModePrecedence::ARBITRATION_ORDER {
        assert_eq!(
            serde_json::to_value(level).unwrap(),
            Value::from(level.as_wire())
        );
    }
}
