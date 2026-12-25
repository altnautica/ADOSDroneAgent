use super::*;

/// The forwarder reports no counters, so a fresh relay state publishes
/// them as null rather than a zero it never measured.
#[test]
fn fragment_counters_are_null_not_zero() {
    let v = serde_json::to_value(RelayState::default()).unwrap();
    assert!(v["fragments_seen"].is_null());
    assert!(v["fragments_forwarded"].is_null());
}

#[test]
fn relay_state_json_shape() {
    let s = RelayState {
        drone_iface: "wlan0".into(),
        receiver_ip: Some("10.0.0.5".into()),
        up: true,
        ..Default::default()
    };
    let v = serde_json::to_value(&s).unwrap();
    for k in [
        "role",
        "drone_iface",
        "channel",
        "receiver_ip",
        "receiver_port",
        "receiver_last_seen_ms",
        "fragments_seen",
        "fragments_forwarded",
        "up",
        "mesh_iface",
        "mesh_adapter",
    ] {
        assert!(v.get(k).is_some(), "missing key {k}");
    }
    assert_eq!(v["role"], "relay");
    assert_eq!(v["receiver_ip"], "10.0.0.5");
}

#[test]
fn receiver_staleness_decision() {
    // No prior receiver → never stale.
    assert!(!receiver_is_stale(0, true, 1_000_000));
    // Up but within grace → not stale.
    assert!(!receiver_is_stale(100_000, true, 110_000));
    // Up and past grace → stale.
    assert!(receiver_is_stale(
        100_000,
        true,
        100_000 + RECEIVER_LOST_GRACE_MS + 1
    ));
    // Already down → not re-fired.
    assert!(!receiver_is_stale(
        100_000,
        false,
        100_000 + RECEIVER_LOST_GRACE_MS + 1
    ));
}

#[test]
fn a_full_relay_sidecar_round_trips() {
    // A relay forwarding to a live receiver: every key and value survives the
    // read and the write back.
    let fixture = r#"{
        "role": "relay",
        "drone_iface": "wlan1",
        "channel": 149,
        "receiver_ip": "10.42.0.5",
        "receiver_port": 5800,
        "receiver_last_seen_ms": 1717000000000,
        "fragments_seen": 12345,
        "fragments_forwarded": 12000,
        "up": true,
        "mesh_iface": "bat0",
        "mesh_adapter": "wlan2"
    }"#;
    let s: RelayState = serde_json::from_str(fixture).expect("deserialize relay fixture");
    assert_eq!(s.role, "relay");
    assert_eq!(s.drone_iface, "wlan1");
    assert_eq!(s.channel, Some(149));
    assert_eq!(s.receiver_ip.as_deref(), Some("10.42.0.5"));
    assert_eq!(s.receiver_port, 5800);
    assert_eq!(s.receiver_last_seen_ms, 1_717_000_000_000);
    assert_eq!(s.fragments_seen, Some(12345));
    assert_eq!(s.fragments_forwarded, Some(12000));
    assert!(s.up);
    assert_eq!(s.mesh_iface, "bat0");
    assert_eq!(s.mesh_adapter.as_deref(), Some("wlan2"));

    // Round-trip back to the same key set + values as the fixture.
    let re = serde_json::to_value(&s).unwrap();
    let orig: serde_json::Value = serde_json::from_str(fixture).unwrap();
    assert_eq!(re, orig);
}

#[test]
fn relay_fixture_null_receiver_ip_locks_option() {
    // A relay with no resolved receiver writes `receiver_ip: null`; the Rust
    // `Option<String>` must accept it as `None` (not a deserialize error).
    let fixture = r#"{
        "role": "relay",
        "drone_iface": "wlan1",
        "receiver_ip": null,
        "receiver_port": 5800,
        "receiver_last_seen_ms": 0,
        "fragments_seen": 0,
        "fragments_forwarded": 0,
        "up": false,
        "mesh_iface": "bat0"
    }"#;
    let s: RelayState = serde_json::from_str(fixture).expect("deserialize null receiver_ip");
    assert!(s.receiver_ip.is_none());
    assert!(!s.up);
    // Re-serializing keeps `receiver_ip: null`.
    let re = serde_json::to_value(&s).unwrap();
    assert!(re["receiver_ip"].is_null());
}

#[test]
fn relay_state_write_to_writes_the_sidecar() {
    // The write seam persists the state to the given path. No env mutation:
    // the temp path is threaded in explicitly, so this test cannot race any
    // other test under the parallel runner.
    let dir = tempfile::tempdir().unwrap();
    let s = RelayState {
        drone_iface: "wlan1".into(),
        up: true,
        ..Default::default()
    };
    let path = dir.path().join("wfb-relay.json");
    s.write_to(&path).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(v["drone_iface"], "wlan1");
    assert_eq!(v["up"], true);
}

#[tokio::test]
async fn write_and_emit_enqueues_one_event_with_an_emitter_and_none_without() {
    // The emitting write ships exactly one gs.relay_state event when an
    // emitter is supplied and nothing with None, regardless of whether the
    // file write succeeds (it is best-effort). The emitter records every
    // enqueue independent of a listening daemon. The on-disk file path is
    // covered by `relay_state_write_to_writes_the_sidecar`; this test threads
    // the temp path in explicitly (no `ADOS_RUN_DIR` mutation) so it never
    // races a sibling test under the parallel runner.
    let dir = tempfile::tempdir().unwrap();
    let s = RelayState {
        drone_iface: "wlan1".into(),
        receiver_ip: Some("10.42.0.5".into()),
        up: true,
        ..Default::default()
    };
    let path = dir.path().join("wfb-relay.json");

    let emitter = ados_protocol::logd::emitter::IngestEmitter::with_socket(
        "ados-groundlink",
        dir.path().join("ingest.sock"),
    );
    let stats = emitter.stats();
    let _ = s.write_and_emit_to(&path, Some(&emitter));
    assert_eq!(stats.enqueued(), 1);

    let none_emitter = ados_protocol::logd::emitter::IngestEmitter::with_socket(
        "ados-groundlink",
        dir.path().join("ingest2.sock"),
    );
    let none_stats = none_emitter.stats();
    let _ = s.write_and_emit_to(&path, None);
    assert_eq!(none_stats.enqueued(), 0);
}
