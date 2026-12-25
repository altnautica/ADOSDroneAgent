use super::*;
use ados_swarmbus::publish::{COUNTER_KEYS, NEIGHBOR_KEYS};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

use ados_control_core::auth::PairingState;
use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
use ados_control_core::state::PairingPaths;

/// An `AppState` for a handler test: a disconnected swarm client (the test primes
/// it directly) and inert paths/clients for everything else. Mirrors the harness
/// the params-route tests use.
fn test_state(dir: &Path) -> AppState {
    let pairing_paths = PairingPaths {
        config: dir.join("config.yaml"),
        pairing_json: dir.join("pairing.json"),
        wfb_key_dir: dir.join("wfb"),
        bind_state: dir.join("bind-state.json"),
        profile_conf: dir.join("profile.conf"),
        mesh_role: dir.join("mesh-role"),
        relay_secret: dir.join("relay-peer-secret"),
    };
    AppState::new(
        Arc::new(PairingState::with_path(dir.join("pairing.json"))),
        StateIpcClient::disconnected(),
        MavlinkIpcClient::new(dir.join("absent-mavlink.sock")),
        LogdQueryClient::new(dir.join("absent-logd.sock")),
        dir.join("board.json"),
        pairing_paths,
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            dir.join("dashboard-pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            dir.join("mcp-token.json"),
        )),
    )
}

/// A live payload, in the exact shape the bus publishes.
fn published() -> Value {
    json!({
        "fleet_id": 1,
        "slot": 0,
        "sender_id": "00112233445566ff",
        "slot_conflict": false,
        "fleet_key_bound": true,
        "swarm_stop": {"latched": false, "epoch": 4},
        "directive": {
            "epoch": 4,
            "mode": "hold",
            "formation": "line",
            "spacing_m": 10.0,
            "goal": null,
            "slots": [3],
            "expires_in_ms": 60_000,
        },
        "own": null,
        "neighbors": [{
            "slot": 3,
            "device_id": "ados-abc123",
            "seq_ms": 41234,
            "lat": 12.9716,
            "lon": 77.5946,
            "alt_msl_m": 932.5,
            "vx_ms": 1.2,
            "vy_ms": -0.4,
            "vz_ms": 0.0,
            "heading_deg": 341.6,
            "armed": true,
            "airborne": false,
            "guided": true,
            "emergency": false,
            "gps_ok": true,
            "hero": false,
            "mode_precedence": "hold",
            "behaviour": "hold",
            "table_hash": null,
            "stop_latched": false,
            "stop_epoch": 4,
            "return_alt_m": null,
            "ghost": false,
            "age_ms": 420,
            "rssi_dbm": -48,
            "sender_id": "0303030303030303",
        }],
        "counters": {
            "beacons_tx": 0,
            "beacons_rx": 11,
            "beacons_bad_magic": 0,
            "beacons_bad_tag": 0,
            "beacons_replayed": 0,
            "beacons_slot_conflict": 0,
            "beacons_stale_dropped": 0,
            "neighbors_now": 1,
            "ghosts_now": 0,
        },
        "slots": [],
        "radio": {"open": true, "iface": "wlan1"},
    })
}

/// A fresh published table is served through with its values unchanged, plus
/// the freshness keys. Mission Control is typed against this body, so the route
/// must not reshape it.
#[tokio::test]
async fn a_fresh_table_is_served_unchanged_and_marked_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    state.swarm.set_for_test(published());
    let Json(mut got) = get_neighbors(State(state)).await;
    assert_eq!(got["table_state"], json!("fresh"));
    assert!(got["table_age_ms"].as_u64().unwrap() < 1000);
    let obj = got.as_object_mut().unwrap();
    obj.remove("table_state");
    obj.remove("table_age_ms");
    // The row's age advances by however long the table was held (a few ms
    // here); everything else is served as published.
    let row_age = got["neighbors"][0]["age_ms"].as_u64().unwrap();
    assert!((420..1420).contains(&row_age));
    got["neighbors"][0]["age_ms"] = json!(420);
    let left = got["directive"]["expires_in_ms"].as_u64().unwrap();
    assert!((59_000..=60_000).contains(&left));
    got["directive"]["expires_in_ms"] = json!(60_000);
    assert_eq!(got, published());
    // Every contract key is present on the row and in the counters.
    for k in NEIGHBOR_KEYS {
        assert!(got["neighbors"][0].get(k).is_some(), "row is missing {k}");
    }
    for k in COUNTER_KEYS {
        assert!(got["counters"].get(k).is_some(), "counters missing {k}");
    }
}

/// A bus that went quiet leaves its last table held with every row frozen. Past
/// the stale bound it must be reported stale with no rows, not served as a live
/// fleet, and the consolidated route must drop the block.
#[tokio::test]
async fn a_table_that_stopped_arriving_is_reported_stale_not_served() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let age = TABLE_STALE_AFTER + Duration::from_secs(1);
    state.swarm.set_for_test_aged(published(), age);
    assert!(neighbors_for_full_status(&state).is_none());
    let Json(got) = get_neighbors(State(state)).await;
    assert_eq!(got["table_state"], json!("stale"));
    assert!(got["table_age_ms"].as_u64().unwrap() >= age.as_millis() as u64);
    assert_eq!(got["neighbors"], json!([]));
    assert_eq!(got["fleet_id"], Value::Null);
}

/// With no bus running the body is the degraded shape — structurally complete, so
/// a client parses it, and null-identified, so it does not claim a fleet. The
/// route is guaranteed 200 on every profile, so this is a real answer, not an
/// error path.
#[tokio::test]
async fn no_published_table_yields_the_degraded_body_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let Json(got) = get_neighbors(State(test_state(dir.path()))).await;
    assert_eq!(got["table_state"], json!("absent"));
    assert_eq!(got["table_age_ms"], Value::Null);
    assert_eq!(got["fleet_id"], Value::Null, "a guessed fleet id is a lie");
    assert_eq!(got["slot"], Value::Null);
    assert_eq!(got["neighbors"], json!([]));
    for k in COUNTER_KEYS {
        assert_eq!(got["counters"][k], json!(0), "{k} must be zero, not absent");
    }
}

/// The consolidated route omits the key when the bus is silent, because an empty
/// array would claim "no neighbours heard" — a different fact from "no bus".
#[test]
fn the_full_status_block_is_omitted_when_the_bus_is_silent() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    assert!(neighbors_for_full_status(&state).is_none());

    state.swarm.set_for_test(published());
    let block = neighbors_for_full_status(&state).expect("a published table folds in");
    assert_eq!(block.as_array().unwrap().len(), 1);
    assert_eq!(
        block[0]["device_id"],
        published()["neighbors"][0]["device_id"]
    );
}

/// A row's `age_ms` is frozen at publish time. Served from a table held for a
/// while, it must include that hold, and a row that has aged past the bus's
/// neighbour-stale bound must not be served as a live neighbour.
#[tokio::test]
async fn row_ages_include_the_time_the_table_was_held() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let mut table = published();
    let stale_ms = ados_swarm::NEIGHBOR_STALE.as_millis() as u64;
    let mut old_row = table["neighbors"][0].clone();
    old_row["slot"] = json!(7);
    old_row["age_ms"] = json!(stale_ms - 100);
    let mut flying = old_row.clone();
    flying["slot"] = json!(8);
    flying["airborne"] = json!(true);
    let rows = table["neighbors"].as_array_mut().unwrap();
    rows.extend([old_row, flying]);
    table["counters"]["neighbors_now"] = json!(3);
    table["directive"]["expires_in_ms"] = json!(400);
    let held = Duration::from_millis(500);
    state.swarm.set_for_test_aged(table, held);

    let Json(got) = get_neighbors(State(state)).await;
    assert_eq!(got["table_state"], json!("fresh"));
    let rows = got["neighbors"].as_array().unwrap();
    // Landed and silent is gone; flying and silent is a ghost to keep clear of.
    let slots: Vec<_> = rows.iter().map(|r| (&r["slot"], &r["ghost"])).collect();
    assert_eq!(
        slots,
        [(&json!(3), &json!(false)), (&json!(8), &json!(true))]
    );
    assert!(rows[0]["age_ms"].as_u64().unwrap() >= 920);
    assert_eq!(got["counters"]["neighbors_now"], json!(1));
    assert_eq!(got["counters"]["ghosts_now"], json!(1));
    assert_eq!(got["directive"], Value::Null, "its time ran out meanwhile");
}

/// A genuinely empty table from a RUNNING bus is `[]`, which is a real answer and
/// must be folded in rather than omitted — that is the distinction the omit rule
/// above exists to preserve.
#[tokio::test]
async fn a_running_bus_with_no_neighbours_folds_in_an_empty_array() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    state.swarm.set_for_test(json!({
        "fleet_id": 1,
        "slot": 2,
        "neighbors": [],
        "counters": {"beacons_tx": 40, "neighbors_now": 0},
    }));
    assert_eq!(neighbors_for_full_status(&state), Some(json!([])));
    // And the dedicated route reports the real identity and counters.
    let Json(got) = get_neighbors(State(state)).await;
    assert_eq!(got["fleet_id"], json!(1));
    assert_eq!(got["slot"], json!(2));
    assert_eq!(got["counters"]["beacons_tx"], json!(40));
}

/// A payload from a skewed agent build must still answer for every key the GCS
/// store requires, rather than being passed through with keys missing.
#[tokio::test]
async fn a_partial_payload_is_normalised_to_the_full_contract() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    state
        .swarm
        .set_for_test(json!({"fleet_id": 9, "neighbors": [{"slot": 4}]}));
    let Json(got) = get_neighbors(State(state)).await;
    assert_eq!(got["fleet_id"], json!(9));
    assert_eq!(got["slot"], Value::Null, "omitted by the producer");
    for k in COUNTER_KEYS {
        assert!(got["counters"].get(k).is_some(), "counters missing {k}");
    }
}

/// The route must be reachable on a DRONE profile, not just a ground station.
/// That is the decentralization property the whole bus exists for: query a drone
/// with the ground station off and it still lists every other drone. A
/// profile-gated 404 here would silently turn the bus into a fan-out.
#[tokio::test]
async fn the_route_is_profile_agnostic() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.yaml"), "agent:\n  profile: drone\n").unwrap();
    let state = test_state(dir.path());
    state.swarm.set_for_test(json!({
        "fleet_id": 1,
        "slot": 5,
        "neighbors": [{"slot": 3}, {"slot": 9}],
        "counters": {"neighbors_now": 2},
    }));
    let Json(got) = get_neighbors(State(state)).await;
    assert_eq!(got["slot"], json!(5), "the drone reports its own slot");
    assert_eq!(got["neighbors"].as_array().unwrap().len(), 2);
}

/// Answer one command on a socket the way the bus does, and return the request.
#[cfg(unix)]
async fn answer(path: &Path, reply: Value) -> tokio::task::JoinHandle<Value> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let out = format!("{reply}\n");
        stream.get_mut().write_all(out.as_bytes()).await.unwrap();
        serde_json::from_str(&line).unwrap()
    })
}

async fn body_of(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096).await;
    (status, serde_json::from_slice(&bytes.unwrap()).unwrap())
}

#[cfg(unix)]
#[tokio::test]
async fn an_order_is_handed_to_the_bus_with_a_floor_and_its_answer_returned() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cmd.sock");
    let bus = answer(&sock, json!({"ok": true, "epoch": 91, "on_air": true})).await;
    let Json(issued) = issue(&sock, json!({"cmd": "stop"})).await.expect("issued");
    let expected = SwarmOrderIssued {
        ok: true,
        epoch: 91,
        on_air: true,
    };
    assert_eq!(issued, expected);
    let request = bus.await.unwrap();
    assert_eq!(request["cmd"], json!("stop"));
    assert!(
        request["floor"].as_u64().unwrap() > 1_700_000_000,
        "UTC seconds"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_refusal_and_a_silent_bus_are_errors_with_their_code() {
    let dir = tempfile::tempdir().unwrap();
    for (n, (code, status)) in [
        ("swarm_stop_latched", StatusCode::CONFLICT),
        ("fleet_key_unbound", StatusCode::CONFLICT),
        ("invalid_directive", StatusCode::UNPROCESSABLE_ENTITY),
    ]
    .into_iter()
    .enumerate()
    {
        let sock = dir.path().join(format!("{n}.sock"));
        let reply = json!({"ok": false, "error": code, "message": "why"});
        let _bus = answer(&sock, reply).await;
        let refusal = issue(&sock, json!({"cmd": "directive"})).await.unwrap_err();
        let (got, body) = body_of(refusal).await;
        assert_eq!(got, status, "{code}");
        assert_eq!(body, json!({"error": code, "message": "why"}));
    }
    let absent = issue(&dir.path().join("absent.sock"), json!({"cmd": "stop"})).await;
    let (status, body) = body_of(absent.unwrap_err()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], json!("swarm_bus_unavailable"));
}

/// The motion lock holds for a directive as it does for the configured mode.
#[tokio::test]
async fn a_directive_that_moves_the_fleet_is_locked_like_the_mode() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["formation", "flocking"] {
        let directive = SwarmDirectiveRequest {
            mode: mode.to_string(),
            formation: None,
            spacing_m: None,
            goal: None,
            slots: vec![1, 2],
            ttl_s: 60,
        };
        let refusal = post_directive(State(test_state(dir.path())), Json(directive)).await;
        let (status, body) = body_of(refusal.unwrap_err()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"], json!("swarm_motion_locked"));
    }
}
