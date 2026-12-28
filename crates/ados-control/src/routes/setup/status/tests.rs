use super::*;
use crate::routes::recording_route_tests::state_for_profile;
use ados_control_core::state::NodePaths;
use serde_json::json;

const DETECTED: &str = r#"{"profile": "ground_station", "source": "detected",
    "ground_score": 4, "air_score": 0, "visor_score": 0,
    "signals": {"oled_i2c": true}, "detected_at": "2026-01-01T00:00:00Z"}"#;

/// A node with a stored detection, so a read does not probe the test host.
fn node(config: &str) -> (tempfile::TempDir, AppState) {
    let (dir, app) = state_for_profile("drone");
    std::fs::write(&app.paths.config, config).unwrap();
    let paths = NodePaths {
        etc_dir: dir.path().join("etc"),
        var_dir: dir.path().join("var"),
        ..(*app.paths).clone()
    };
    std::fs::create_dir_all(&paths.run_dir).unwrap();
    std::fs::write(paths.run_dir.join("profile-detect.json"), DETECTED).unwrap();
    (dir, app.with_node_paths(paths))
}

#[tokio::test]
async fn an_explicit_profile_is_the_operators_and_a_detected_one_is_not() {
    let (_dir, state) = node("agent:\n  profile: drone\n  name: rig\n");
    let s = build(&state, None).await;
    assert_eq!(s.profile, "drone");
    assert_eq!(s.device_name, "rig");
    assert_eq!(s.profile_source, ProfileSource::User);
    assert!(s.profile_suggestion.confirmed);
    assert_eq!(s.profile_suggestion.detected.as_str(), "ground_station");
    assert_eq!(s.hardware_check.unwrap().profile, "drone");

    let (_dir, state) = node("agent:\n  profile: auto\n");
    let s = build(&state, None).await;
    assert_eq!(s.profile_source, ProfileSource::Detected);
    assert!(!s.profile_suggestion.confirmed);
    assert!(s.profile_suggestion.signals["oled_i2c"]);
    // What is checked is what was detected.
    assert_eq!(s.hardware_check.unwrap().profile, "ground_station");
    assert!(!s.setup_complete);
}

#[tokio::test]
async fn finishing_and_skipping_are_reported() {
    let (_dir, state) = node("agent:\n  profile: drone\n");
    let video = axum::extract::Path("video".to_string());
    let _ = wizard::skip_step(State(state.clone()), video)
        .await
        .unwrap();
    let _ = wizard::skip(State(state.clone())).await.unwrap();
    let s = build(&state, None).await;
    assert!(s.setup_skipped && !s.setup_finalized);
    assert_eq!(s.skipped_steps, ["video"]);
    let step = s.steps.iter().find(|x| x.id == "video").unwrap();
    assert_eq!(step.state, SetupStepState::Optional);
    let _ = wizard::finish(State(state.clone())).await.unwrap();
    let s = build(&state, None).await;
    assert!(s.setup_finalized && s.setup_complete && !s.setup_skipped);
}

#[tokio::test]
async fn a_forged_host_is_not_echoed() {
    let (_dir, state) = node("agent:\n  profile: drone\n");
    let s = build(&state, Some("attacker.example.com")).await;
    let body = serde_json::to_string(&s).unwrap();
    assert!(!body.contains("attacker"));
    let s = build(&state, Some("127.0.0.1:8080")).await;
    let own = "http://127.0.0.1:8080/setup";
    assert!(s.access_urls.iter().any(|u| u.url == own));
}

#[tokio::test]
async fn the_tunnel_block_says_why_it_is_not_up() {
    let (dir, _) = node("");
    let token = dir.path().join("token");
    let yaml = format!(
        "remote_access:\n  provider: cloudflare\n  public_urls: [https://a.example.com]\n\
         \x20 cloudflare:\n    enabled: true\n    token_path: {}\n\
         \x20   setup_url: https://a.example.com\n    api_url: https://b.example.com\n",
        token.display()
    );
    let config = Config::of(&yaml);
    let r = remote_access(&config).await;
    assert_eq!(r.provider, RemoteProvider::Cloudflare);
    assert_eq!(r.status, RemoteState::Error);
    assert!(!r.configured && !r.error.is_empty());
    assert_eq!(
        r.public_urls,
        ["https://a.example.com", "https://b.example.com"]
    );
    std::fs::write(&token, "t").unwrap();
    let r = remote_access(&config).await;
    assert!(r.configured && r.error.is_empty());
    let off = remote_access(&Config::of("")).await;
    assert_eq!(off.status, RemoteState::Disabled);
}

#[test]
fn only_the_raw_mavlink_socket_is_offered() {
    let fc = Fc::from_snapshot(&json!({"fc_connected": true, "fc_baud": 921600}));
    let m = mavlink_access(&Config::of(""), &fc, "node.local");
    assert!(m.connected);
    assert_eq!(m.baud, Some(921600));
    assert_eq!(m.websocket_url.as_deref(), Some("ws://node.local:8765/"));
    assert_eq!(m.tcp_url.as_deref(), Some("tcp://node.local:5760"));
    assert!(m.authenticated_websocket_url.is_none());
    assert!(m.authenticated_websocket_path.is_none());
}

#[test]
fn a_truncated_radio_key_is_not_a_bond() {
    let dir = tempfile::tempdir().unwrap();
    let bound = || read_local(dir.path(), dir.path(), dir.path()).radio_bound;
    assert!(!bound());
    std::fs::write(dir.path().join("rx.key"), [0u8; 10]).unwrap();
    assert!(!bound());
    std::fs::write(dir.path().join("rx.key"), [0u8; 64]).unwrap();
    assert!(bound());
}

/// The name shown is the one to join: what the hotspot broadcasts, or what it
/// will once it is on. The saved text may hold a placeholder, or a name the
/// hotspot does not use.
#[test]
fn the_hotspot_name_is_the_one_on_the_air() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::of("network:\n  hotspot:\n    ssid: ADOS-{device_id}\n");
    let shown = || {
        let local = read_local(dir.path(), dir.path(), dir.path());
        network_status(&config, &local, None, 8080, "58c27faf").hotspot_ssid
    };
    assert_eq!(shown(), "ADOS-GS-58C2");
    let status = ados_net::managers::HotspotStatus {
        ssid: "ADOS-GS-FIELD".into(),
        ..Default::default()
    };
    let body = serde_json::to_vec(&status).unwrap();
    std::fs::write(dir.path().join(AP_GUARD_JSON), body).unwrap();
    assert_eq!(shown(), "ADOS-GS-FIELD");
}
