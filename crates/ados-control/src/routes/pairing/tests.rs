use super::*;
use axum::response::IntoResponse;

/// The bind-state fold as the JSON `/api/pairing/info` serves.
fn read_bind_state(paths: &PairingPaths) -> Value {
    serde_json::to_value(super::read_bind_state(paths)).unwrap()
}

#[test]
fn fc_triple_is_disconnected_with_nulls_when_the_snapshot_is_absent() {
    let (c, p, b) = fc_from_snapshot(None);
    assert_eq!(c, json!(false));
    // Pairing-info uses null (not the status route's "" / 0).
    assert_eq!(p, Value::Null);
    assert_eq!(b, Value::Null);
}

#[test]
fn fc_triple_reads_a_connected_snapshot() {
    let snap = json!({
        "fc_connected": true,
        "fc_port": "/dev/ttyACM0",
        "fc_baud": 115200,
    });
    let (c, p, b) = fc_from_snapshot(Some(&snap));
    assert_eq!(c, json!(true));
    assert_eq!(p, json!("/dev/ttyACM0"));
    assert_eq!(b, json!(115200));
}

#[test]
fn fc_triple_treats_empty_port_and_zero_baud_as_null() {
    let snap = json!({
        "fc_connected": false,
        "fc_port": "",
        "fc_baud": 0,
    });
    let (c, p, b) = fc_from_snapshot(Some(&snap));
    assert_eq!(c, json!(false));
    assert_eq!(p, Value::Null);
    assert_eq!(b, Value::Null);
}

#[test]
fn bind_state_is_null_for_an_absent_sentinel() {
    let dir = tempfile::tempdir().unwrap();
    let paths = test_paths(dir.path());
    assert_eq!(read_bind_state(&paths), Value::Null);
}

#[test]
fn bind_state_is_null_when_the_sentinel_has_no_state() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bind-state.json"), r#"{"phase":"x"}"#).unwrap();
    let paths = test_paths(dir.path());
    assert_eq!(read_bind_state(&paths), Value::Null);
}

#[test]
fn bind_state_folds_the_six_fields_when_state_is_present() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
            dir.path().join("bind-state.json"),
            r#"{"state":"binding","phase":"key_transfer","active":true,"error":null,"finished_at":123.0,"fingerprint":"ab"}"#,
        )
        .unwrap();
    let paths = test_paths(dir.path());
    let bs = read_bind_state(&paths);
    let obj = bs.as_object().expect("bind_state object");
    let keys: std::collections::BTreeSet<_> = obj.keys().cloned().collect();
    let want: std::collections::BTreeSet<_> = [
        "state",
        "phase",
        "active",
        "error",
        "finished_at",
        "fingerprint",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(keys, want, "bind_state folds exactly the six FastAPI keys");
    assert_eq!(bs["state"], json!("binding"));
    assert_eq!(bs["active"], json!(true));
    assert_eq!(bs["error"], Value::Null);
}

#[test]
fn bind_state_missing_active_folds_to_false() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bind-state.json"), r#"{"state":"done"}"#).unwrap();
    let paths = test_paths(dir.path());
    let bs = read_bind_state(&paths);
    assert_eq!(bs["active"], json!(false));
    assert_eq!(bs["phase"], Value::Null);
}

fn test_state(dir: &std::path::Path) -> AppState {
    AppState::new(
        std::sync::Arc::new(ados_control_core::auth::PairingState::with_path(
            dir.join("pairing.json"),
        )),
        ados_control_core::ipc::StateIpcClient::disconnected(),
        ados_control_core::ipc::MavlinkIpcClient::new(dir.join("absent-mavlink.sock")),
        ados_control_core::ipc::LogdQueryClient::new(dir.join("absent-logd.sock")),
        dir.join("board.json"),
        test_paths(dir),
        std::sync::Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            dir.join("dashboard-pin.json"),
        )),
        std::sync::Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            dir.join("mcp-token.json"),
        )),
    )
}

fn claim_body(user: &str) -> Json<ClaimRequest> {
    Json(ClaimRequest {
        user_id: user.to_string(),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_claims_hand_out_one_key() {
    // Two browsers claiming at once used to both get 200 with different
    // keys; the loser's key then failed every request.
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let calls: Vec<_> = (0..8)
        .map(|i| {
            let state = state.clone();
            tokio::spawn(async move {
                claim_pairing(State(state), HeaderMap::new(), claim_body(&format!("u{i}")))
                    .await
                    .into_response()
                    .status()
            })
        })
        .collect();
    let mut ok = 0;
    for call in calls {
        match call.await.unwrap() {
            StatusCode::OK => ok += 1,
            StatusCode::CONFLICT => {}
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!(ok, 1, "exactly one claim succeeds");
}

#[tokio::test]
async fn a_relayed_claim_is_refused_even_on_an_unpaired_node() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let mut headers = HeaderMap::new();
    headers.insert(
        ados_control_core::auth::RELAYED_HEADER,
        "1".parse().unwrap(),
    );
    let resp = claim_pairing(State(state), headers, claim_body("radio"))
        .await
        .into_response();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(
        !dir.path().join("pairing.json").exists(),
        "nothing was minted"
    );
}

#[tokio::test]
async fn the_gate_sees_a_claim_and_an_unpair_at_once() {
    // The edge gate's pairing posture is TTL-cached. Primed as unpaired, it
    // used to answer the claiming browser's first keyed request (sent
    // straight after the claim) with the unpaired 403.
    use ados_protocol::pairing_posture::Pairing;
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    assert_eq!(state.pairing.current(), Pairing::Unpaired);
    let resp = claim_pairing(State(state.clone()), HeaderMap::new(), claim_body("u"))
        .await
        .into_response();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let key = serde_json::from_slice::<Value>(&body).unwrap()["api_key"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(state.pairing.current(), Pairing::Paired(key.clone()));
    assert!(state.pairing.credential_valid(Some(&key)));

    let resp = unpair(State(state.clone())).await.into_response();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(state.pairing.current(), Pairing::Unpaired);
    assert!(!state.pairing.credential_valid(Some(&key)));
}

/// The typed `/api/pairing/info` body carries all 18 fields, nulls included.
#[tokio::test]
async fn pairing_info_emits_every_field_even_when_null() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let Ok(Json(info)) = get_pairing_info(State(state)).await else {
        panic!("an absent pairing file reads as unpaired");
    };
    let body = serde_json::to_value(info).unwrap();
    let mut keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "bind_state",
            "board",
            "device_id",
            "fc_baud",
            "fc_connected",
            "fc_port",
            "mdns_host",
            "name",
            "owner_id",
            "paired",
            "paired_at",
            "profile",
            "radio",
            "radio_paired",
            "radio_peer_device_id",
            "role",
            "runtime_mode",
            "version",
        ]
    );
    assert_eq!(body["paired"], json!(false));
    assert_eq!(body["bind_state"], Value::Null);
    assert_eq!(body["radio"], Value::Null);
    assert_eq!(body["fc_connected"], json!(false));
    assert_eq!(body["fc_port"], Value::Null);
    assert_eq!(body["fc_baud"], Value::Null);
    assert!(
        !dir.path().join("pairing.json").exists(),
        "a probe never writes"
    );
}

fn test_paths(dir: &std::path::Path) -> PairingPaths {
    PairingPaths {
        config: dir.join("config.yaml"),
        pairing_json: dir.join("pairing.json"),
        wfb_key_dir: dir.join("wfb"),
        bind_state: dir.join("bind-state.json"),
        profile_conf: dir.join("profile.conf"),
        mesh_role: dir.join("mesh-role"),
        relay_secret: dir.join("relay-peer-secret"),
    }
}
