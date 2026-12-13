use super::*;

/// A tempdir holding a config.yaml with `config_body`.
struct Env {
    _dir: tempfile::TempDir,
    config: PathBuf,
}

fn with_config(config_body: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    std::fs::write(&config, config_body).unwrap();
    Env { _dir: dir, config }
}

/// The golden role body the GCS reads on a relay-role and a direct-role
/// ground station: the direct role owns the single-node receive plane.
#[test]
fn role_body_is_the_golden_shape() {
    let all = json!([
        "ados-wfb-rx.service",
        "ados-batman.service",
        "ados-wfb-relay.service",
        "ados-wfb-receiver.service",
    ]);
    assert_eq!(
        json!(role_body("relay", &Ok("relay".to_string()))),
        json!({
            "role": "relay",
            "configured": "relay",
            "supported": ["direct", "relay", "receiver"],
            "units": ["ados-batman.service", "ados-wfb-relay.service"],
            "all_mesh_units": all,
        })
    );
    assert_eq!(
        json!(role_body("direct", &Ok("direct".to_string())))["units"],
        json!(["ados-wfb-rx.service"])
    );
}

#[test]
fn role_config_default_is_direct_when_section_absent() {
    let env = with_config("agent:\n  profile: ground_station\n");
    assert_eq!(configured_role_at(&env.config).unwrap(), "direct");
}

#[test]
fn mesh_config_defaults_match_the_model_when_the_section_is_absent() {
    // A config with no ground_station section reads the MeshConfig defaults.
    let env = with_config("agent:\n  profile: ground_station\n");
    let want = json!({
        "mesh_id": null,
        "carrier": "802.11s",
        "channel": 1,
        "raw_channel": 36,
        "share_pct": 20,
        "bat_iface": "bat0",
        "interface_override": null,
    });
    assert_eq!(json!(mesh_config_body(mesh_config_at(&env.config))), want);
}

#[test]
fn mesh_config_reads_the_configured_values() {
    let body = "ground_station:\n  mesh:\n    mesh_id: site-a\n    carrier: ibss\n    channel: 6\n    bat_iface: bat1\n    interface_override: wlan2\n";
    let env = with_config(body);
    assert_eq!(
        json!(mesh_config_body(mesh_config_at(&env.config))),
        json!({
            "mesh_id": "site-a",
            "carrier": "ibss",
            "channel": 6,
            "raw_channel": 36,
        "share_pct": 20,
            "bat_iface": "bat1",
            "interface_override": "wlan2",
        })
    );
}

#[test]
fn malformed_config_reports_config_error_not_defaults() {
    let env = with_config("ground_station:\n  mesh:\n    channel: not-a-number\n");
    let body = json!(mesh_config_body(mesh_config_at(&env.config)));
    assert!(body["configError"].as_str().is_some_and(|e| !e.is_empty()));
    assert!(body.get("channel").is_none(), "default leaked: {body}");

    let env = with_config("ground_station: [unterminated\n");
    let role = json!(role_body("direct", &configured_role_at(&env.config)));
    assert!(role.get("configured").is_none(), "default leaked: {role}");
    assert!(role["configError"].as_str().is_some());
}

#[test]
fn mesh_slice_conforms_to_the_schema() {
    ados_config::schema::assert_slice_conforms::<MeshConfig>(MESH_POINTER);
}

#[test]
fn slicers_default_to_empty_collections() {
    // An empty snapshot yields the empty-list / null defaults.
    let empty = Map::new();
    assert_eq!(json!(slice_neighbors(&empty)), json!({"neighbors": []}));
    assert_eq!(json!(slice_routes(&empty)), json!({"routes": []}));
    assert_eq!(
        json!(slice_gateways(&empty)),
        json!({"gateways": [], "selected": null})
    );
}

#[test]
fn slicers_project_a_populated_snapshot() {
    // The neighbors list is shared by /mesh/neighbors and /mesh/routes.
    let mut snap = Map::new();
    snap.insert("neighbors".to_string(), json!([{"mac": "aa:bb"}]));
    snap.insert("gateways".to_string(), json!([{"mac": "cc:dd"}]));
    snap.insert("selected_gateway".to_string(), json!("cc:dd"));
    assert_eq!(
        json!(slice_neighbors(&snap)),
        json!({"neighbors": [{"mac": "aa:bb"}]})
    );
    assert_eq!(
        json!(slice_routes(&snap)),
        json!({"routes": [{"mac": "aa:bb"}]})
    );
    assert_eq!(
        json!(slice_gateways(&snap)),
        json!({"gateways": [{"mac": "cc:dd"}], "selected": "cc:dd"})
    );
}

#[test]
fn a_mesh_sidecar_a_dead_poll_loop_left_behind_reads_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesh-state.json");
    std::fs::write(&path, r#"{"up":true,"neighbors":[{"id":"a"}]}"#).unwrap();
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    let live = fresh_mesh_sidecar(&path, written + std::time::Duration::from_secs(1));
    assert_eq!(live["up"], json!(true));
    let dead = fresh_mesh_sidecar(&path, written + mesh_fresh_window() * 2);
    assert_eq!(dead, Map::new());
    assert_eq!(json!(slice_neighbors(&dead)), json!({"neighbors": []}));
}

#[test]
fn not_in_mesh_is_404() {
    assert_eq!(not_in_mesh().status(), StatusCode::NOT_FOUND);
}
