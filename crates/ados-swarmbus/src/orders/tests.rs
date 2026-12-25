use super::*;
use serde_json::json;

const TTL: Duration = Duration::from_secs(60);

fn directive() -> Directive {
    Directive {
        mode: SwarmMode::Formation,
        formation: FormationName::Wedge,
        spacing_m: 12.5,
        goal: Some(GeoPoint {
            lat_deg: 12.9716,
            lon_deg: -77.5946,
            alt_msl_m: 4_150.5,
        }),
        slots: [1u8, 3, 24].into_iter().collect(),
    }
}

#[test]
fn orders_round_trip_through_the_wire() {
    let full = FleetOrders {
        latch_epoch: 0x0102_0304,
        stopped: false,
        directive_epoch: 0xA0B0_C0D0,
        directive: Some((directive(), Duration::from_millis(59_250))),
    };
    let stopped = FleetOrders {
        stopped: true,
        directive: None,
        ..full
    };
    let without_goal = FleetOrders {
        directive: Some((
            Directive {
                goal: None,
                ..directive()
            },
            TTL,
        )),
        ..full
    };
    for orders in [full, stopped, without_goal] {
        assert_eq!(decode(&encode(&orders)), Some(orders));
    }
}

#[test]
fn a_body_this_build_does_not_know_is_not_half_read() {
    let wire = encode(&FleetOrders {
        latch_epoch: 1,
        stopped: false,
        directive_epoch: 2,
        directive: Some((directive(), TTL)),
    });
    assert_eq!(decode(&wire[..ORDERS_WIRE_LEN - 1]), None);
    for (offset, unknown) in [(9, 7u8), (10, 9)] {
        let mut newer = wire;
        newer[offset] = unknown;
        assert_eq!(decode(&newer), None);
    }
}

/// An order goes out for a while after it is issued, and then again whenever a
/// peer shows it holds something else. A node with no orders stays quiet.
#[test]
fn orders_repeat_until_everybody_heard_holds_them() {
    let t = Instant::now();
    let mut book = OrderBook::default();
    assert!(!book.due(t, [(0, false), (9, true)].into_iter()));
    let epoch = book.latch(true, 0, 0, t);
    assert!(book.due(t, std::iter::empty()), "said even to nobody heard");
    let later = t + RESEND_FOR;
    assert!(!book.due(later, std::iter::empty()));
    assert!(!book.due(later, [(epoch, true)].into_iter()));
    assert!(book.due(later, [(epoch, true), (epoch - 1, false)].into_iter()));
    assert!(
        book.due(later, [(epoch + 5, false)].into_iter()),
        "a peer ahead that missed the stop is told too"
    );
}

#[test]
fn the_latch_and_the_epochs_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orders.json");
    assert_eq!(OrderBook::load(&path).state().epoch(), 0);

    let t = Instant::now();
    let mut book = OrderBook::default();
    assert_eq!(book.take_unsaved(), None, "nothing to write yet");
    book.direct(directive(), TTL, 0, 40, t).unwrap();
    let captured = book.state().orders(t);
    book.latch(true, 0, 0, t);
    std::fs::write(&path, book.take_unsaved().expect("changed")).unwrap();
    assert_eq!(book.take_unsaved(), None, "written once");
    book.mark_unsaved();
    assert!(book.take_unsaved().is_some(), "a failed write is retried");

    let mut back = OrderBook::load(&path);
    assert!(back.state().stopped());
    assert_eq!(back.state().epoch(), 41);
    assert!(!back.merge(&captured, t).any(), "still old after a restart");
    assert_eq!(back.take_unsaved(), None);

    std::fs::write(&path, b"{ not json").unwrap();
    assert_eq!(OrderBook::load(&path).state().epoch(), 0);
}

#[test]
fn a_request_is_checked_before_it_becomes_an_order() {
    let request = |edit: serde_json::Value| {
        let mut body = json!({
            "mode": "formation",
            "formation": "column",
            "spacing_m": 15,
            "goal": {"lat": 12.9, "lon": 77.5, "alt_msl_m": 905.0},
            "slots": [1, 2],
            "ttl_s": 120,
        });
        for (k, v) in edit.as_object().unwrap() {
            body[k] = v.clone();
        }
        serde_json::from_value::<DirectiveRequest>(body)
            .map_err(|e| e.to_string())
            .and_then(|r| r.check().map_err(str::to_string))
    };
    let (d, ttl) = request(json!({})).expect("valid");
    assert_eq!(d.formation, FormationName::Column);
    assert_eq!((d.spacing_m, ttl.as_secs()), (15.0, 120));
    assert!(d.slots.contains(1) && d.slots.contains(2) && !d.slots.contains(3));
    assert!(request(json!({"goal": null})).is_ok(), "hold together here");

    for bad in [
        json!({"slots": []}),
        json!({"slots": [0]}),
        json!({"slots": [25]}),
        json!({"ttl_s": 4}),
        json!({"ttl_s": 601}),
        json!({"spacing_m": 0}),
        json!({"mode": "murmuration"}),
        json!({"formation": "diamond"}),
        json!({"surprise": 1}),
        json!({"goal": {"lat": 0.0, "lon": 0.0, "alt_msl_m": 30.0}}),
        json!({"goal": {"lat": 91.0, "lon": 77.5, "alt_msl_m": 30.0}}),
        json!({"goal": {"lat": 12.9, "lon": 190.0, "alt_msl_m": 30.0}}),
        json!({"goal": {"lat": 12.9, "lon": 77.5, "alt_msl_m": 50_000.0}}),
        json!({"goal": {"lat": 12.9, "lon": 77.5}}),
    ] {
        assert!(request(bad.clone()).is_err(), "{bad}");
    }
}
