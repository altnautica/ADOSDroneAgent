use super::*;
use crate::routes::recording_route_tests::state_for_profile;
use ados_control_core::state::NodePaths;

const CONFIG: &str = "agent:\n  profile: drone\n  name: rig\n  extra: kept\n";

fn front(config: &str) -> (tempfile::TempDir, FrontState) {
    let (dir, app) = state_for_profile("drone");
    std::fs::write(&app.paths.config, config).unwrap();
    let paths = NodePaths {
        etc_dir: dir.path().join("etc"),
        var_dir: dir.path().join("var"),
        ..(*app.paths).clone()
    };
    (dir, FrontState::new(app.with_node_paths(paths)))
}

async fn send(front: &FrontState, body: Value) -> ApplyResponse {
    let request = serde_json::from_value(body).unwrap();
    let uri = Uri::from_static("/api/v1/setup/apply");
    let response = apply(State(front.clone()), uri, Json(request)).await;
    response.expect("a batch result").0
}

fn config(front: &FrontState) -> Config {
    Config::read(&front.app.paths.config)
}

#[tokio::test]
async fn every_section_asked_for_is_applied_and_reported() {
    let (dir, front) = front(CONFIG);
    let body = json!({
        "ui": {"theme": "light"},
        "network": {"hotspot_enabled": true},
        "regulatory": {"region": "de"},
        "advanced": {"log_level": "DEBUG", "board_override": "rpi4b"},
        "wfb": {"mcs_index": 3, "topology": "external_5v"},
    });
    let out = send(&front, body).await;
    assert!(out.overall, "{:?}", out.sections);
    assert_eq!(out.sections.len(), 5);
    assert!(out.rolled_back.is_empty() && out.rollback_failed.is_empty());
    let c = config(&front);
    assert_eq!(c.text("/ui/theme"), "light");
    assert!(c.on("/network/hotspot/enabled"));
    assert_eq!(c.text("/network/regulatory/mode"), "region");
    assert_eq!(c.text("/network/regulatory/region"), "DE");
    assert_eq!(c.text("/network/regulatory/ack_operator"), "rig");
    assert_eq!(c.text("/logging/level"), "debug");
    assert_eq!(c.int("/video/wfb/mcs_index"), 3);
    assert_eq!(c.text("/video/wfb/topology"), "external_5v");
    assert_eq!(out.sections["wfb"].data["restart_required"], true);
    let forced = std::fs::read_to_string(dir.path().join("etc/board_override")).unwrap();
    assert_eq!(forced, "rpi4b\n");

    // The region is a decision somebody may ask about later.
    let trail = std::fs::read_to_string(dir.path().join("var/audit.jsonl")).unwrap();
    let records: Vec<Value> = trail
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["kind"], "regulatory.posture_applied");
    assert_eq!(records[0]["actor"], "operator");
    assert_eq!(records[0]["detail"]["region"], "DE");
    assert_eq!(records[0]["detail"]["previous_mode"], "unrestricted");
}

#[tokio::test]
async fn a_refusal_puts_the_earlier_sections_back() {
    let (dir, front) = front(CONFIG);
    let before = config(&front);
    let body = json!({
        "profile": {"profile": "ground_station", "ground_role": "relay", "auto_restart": true},
        "ui": {"theme": "light"},
        "advanced": {"board_override": "rpi4b", "log_level": "debug"},
        "wfb": {"mcs_index": 12},
    });
    let out = send(&front, body).await;
    assert!(!out.overall);
    assert!(!out.sections["wfb"].ok);
    assert_eq!(out.rolled_back, ["advanced", "ui", "profile"]);
    assert!(out.rollback_failed.is_empty(), "{:?}", out.rollback_failed);
    // The restart waits for every section, so none was dispatched.
    let profile = &out.sections["profile"].data;
    assert!(!profile.contains_key("auto_restart_attempted"));
    let after = config(&front);
    for leaf in [
        "/agent/profile",
        "/ground_station/role",
        "/mavlink/injector_arbitration",
        "/ui/theme",
        "/logging/level",
    ] {
        assert_eq!(after.get(leaf), before.get(leaf), "{leaf}");
    }
    assert!(!dir.path().join("etc/board_override").exists());
    // A key the file never set is not pinned to its default by the undo.
    let text = std::fs::read_to_string(&front.app.paths.config).unwrap();
    assert!(!text.contains("theme") && !text.contains("injector_arbitration"));
    assert!(text.contains("extra: kept"));
}

#[tokio::test]
async fn a_later_section_never_runs_after_a_refusal() {
    let (dir, front) = front(CONFIG);
    let body = json!({
        "advanced": {"board_override": "no-such-board"},
        "display": {"display_id": "none"},
    });
    let out = send(&front, body).await;
    assert!(out.sections["advanced"].message.contains("rpi4b"));
    assert!(!out.sections.contains_key("display"));
    assert!(!dir.path().join("etc/display.conf").exists());
}

#[tokio::test]
async fn a_wifi_join_is_its_own_section_after_the_settings() {
    let (_dir, front) = front(CONFIG);
    let body = json!({"network": {
        "wifi_ssid": "Field Net", "wifi_password": "hunter22", "hotspot_enabled": true,
    }});
    let out = send(&front, body).await;
    // No network daemon runs here, so the join fails and the switch goes back.
    assert!(out.sections["network"].ok);
    let wifi = &out.sections["wifi"];
    assert!(!wifi.ok && wifi.message.contains("Field Net"));
    assert!(!json!(out).to_string().contains("hunter22"));
    assert_eq!(out.rolled_back, ["network"]);
    assert!(!config(&front).on("/network/hotspot/enabled"));
}

#[tokio::test]
async fn a_password_or_an_empty_name_alone_is_refused() {
    for network in [json!({"wifi_password": "x"}), json!({"wifi_ssid": " "})] {
        let (_dir, front) = front(CONFIG);
        let out = send(&front, json!({ "network": network })).await;
        assert!(!out.sections["network"].ok);
        assert!(!out.sections.contains_key("wifi"));
    }
}

#[tokio::test]
async fn a_display_the_board_does_not_declare_refuses_the_whole_request() {
    let (_dir, front) = front(CONFIG);
    let request = serde_json::from_value(json!({
        "ui": {"theme": "light"},
        "display": {"display_id": "waveshare35a"},
    }))
    .unwrap();
    let uri = Uri::from_static("/api/v1/setup/apply");
    let out = apply(State(front.clone()), uri, Json(request)).await;
    let refused = out.expect_err("refused").status();
    assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(config(&front).text("/ui/theme"), "dark");
}

#[tokio::test]
async fn a_radio_that_is_not_running_refuses_and_nothing_is_undone_on_it() {
    let (_dir, front) = front(CONFIG);
    let body = json!({"ui": {"theme": "light"}, "wfb": {"channel": 157, "mcs_index": 3}});
    let out = send(&front, body).await;
    let wfb = &out.sections["wfb"];
    assert!(wfb.message.starts_with("WFB channel refused (503)"));
    assert_eq!(wfb.data["native"]["channel"]["status"], 503);
    assert_eq!(out.rolled_back, ["ui"]);
    assert_eq!(
        config(&front).get("/video/wfb/mcs_index"),
        Config::of("").get("/video/wfb/mcs_index")
    );
}

#[tokio::test]
async fn an_armed_vehicle_keeps_its_radio_unless_forced() {
    let (_dir, front) = front(CONFIG);
    let armed = json!({"armed": true, "fc_connected": true, "mavlink_alive": true});
    front.app.state.set_snapshot_for_test(armed);
    let hop = |force: bool| json!({"wfb": {"channel": 157}, "force": force});
    let out = send(&front, hop(false)).await;
    assert_eq!(out.sections["wfb"].data["native"]["channel"]["status"], 409);
    // Forced, it reaches the radio, which is not running here.
    let out = send(&front, hop(true)).await;
    assert_eq!(out.sections["wfb"].data["native"]["channel"]["status"], 503);
}

#[tokio::test]
async fn an_empty_request_changes_nothing() {
    let (_dir, front) = front(CONFIG);
    let out = send(&front, json!({})).await;
    assert!(out.overall && out.sections.is_empty());
    let out = send(
        &front,
        json!({"ui": {}, "network": {}, "regulatory": {}, "wfb": {}}),
    )
    .await;
    assert!(out.overall);
    assert!(out.sections.values().all(|s| s.data["changed"] == false));
    let text = std::fs::read_to_string(&front.app.paths.config).unwrap();
    assert_eq!(text, CONFIG);
}

#[tokio::test]
async fn a_region_must_be_a_country_code() {
    for region in ["", "D", "DEU", "D1"] {
        let (_dir, front) = front(CONFIG);
        let body = json!({"regulatory": {"mode": "region", "region": region}});
        assert!(!send(&front, body).await.overall, "{region:?}");
    }
}
