use super::*;
use ados_protocol::identity::default_node_name;

#[test]
fn a_config_or_profile_that_cannot_be_written_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    // The parent is a file, so nothing can be created under it, as root too.
    let blocked = dir.path().join("etc");
    std::fs::write(&blocked, "").unwrap();
    let conf = blocked.join("profile.conf");
    let config = blocked.join("config.yaml");
    assert!(write_profile_conf(&conf, "drone", "stable", None).is_err());
    assert!(write_default_config(&config, "abcdef012345", None, "drone", None).is_err());

    // An operator's existing config is success and stays as it was.
    let own = dir.path().join("config.yaml");
    std::fs::write(&own, "agent: {}\n").unwrap();
    write_default_config(&own, "abcdef012345", None, "drone", None).unwrap();
    assert_eq!(std::fs::read_to_string(&own).unwrap(), "agent: {}\n");
}

/// The upgrade path of a hotspot on a desktop PC: what one install writes is
/// what the next one, given no flag, resolves and writes again.
#[test]
fn a_personal_hotspot_host_survives_an_upgrade() {
    use ados_protocol::host_kind::{parse_conf, parse_hotspot, HostKind};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("host.conf");
    let mut stored = false;
    for (flag, want) in [
        (Some(true), true),
        (None, true),
        (Some(false), false),
        (None, false),
    ] {
        let hotspot = crate::host::resolve_hotspot(flag, stored, "ground_station");
        write_host_conf(&path, HostKind::Personal, hotspot).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(parse_conf(&body), Some(HostKind::Personal));
        stored = parse_hotspot(&body);
        assert_eq!(stored, want, "{flag:?}");
    }
}

#[test]
fn slugify_lowercases_and_collapses() {
    assert_eq!(slugify_hostname("My Drone 01"), "my-drone-01");
    assert_eq!(slugify_hostname("ALPHA__beta"), "alpha-beta");
    assert_eq!(slugify_hostname("--lead-and-trail--"), "lead-and-trail");
    assert_eq!(slugify_hostname("skynode"), "skynode");
}

#[test]
fn slugify_caps_at_63_and_trims_dash() {
    let long = "a".repeat(70);
    let slug = slugify_hostname(&long);
    assert_eq!(slug.len(), 63);
    // A name whose 63rd char region is a dash must not leave a trailing '-'.
    let dashy = format!("{}-x", "b".repeat(62));
    let s = slugify_hostname(&dashy);
    assert!(!s.ends_with('-'), "slug must not end with '-': {s}");
    assert_eq!(s.len(), 62);
}

#[test]
fn slugify_all_disallowed_is_empty() {
    assert_eq!(slugify_hostname("@@@"), "");
    assert_eq!(slugify_hostname(""), "");
}

/// The generated config carries the identity file's id whole, so config and
/// file can never name the node differently. An 8-char prefix here once
/// made a drone refuse every relayed request addressed by its full id.
#[test]
fn the_generated_config_names_the_node_by_the_identity_file() {
    let id = "4e7a083410f5";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("device-id");
    std::fs::write(&file, format!("{id}\n")).unwrap();

    let cfg = default_config_yaml(id, &default_node_name(id), "drone", "", None, "");
    let parsed: serde_norway::Value = serde_norway::from_str(&cfg).unwrap();
    let configured = parsed["agent"]["device_id"].as_str().unwrap();
    assert_eq!(configured, std::fs::read_to_string(&file).unwrap().trim());
    assert_eq!(
        ados_protocol::identity::resolve(&file, None, Some(configured)),
        configured
    );
    // The name stays a short label.
    assert_eq!(parsed["agent"]["name"].as_str(), Some("ados-4e7a0834"));
}

#[test]
fn default_config_carries_identity_and_blocks() {
    let cfg = default_config_yaml("abcd1234", "skynode", "drone", "/dev/ttyACM0", None, "");
    assert!(cfg.contains("device_id: \"abcd1234\""));
    assert!(cfg.contains("name: \"skynode\""));
    assert!(cfg.contains("profile: \"drone\""));
    assert!(cfg.contains("source: \"serial\"\n  serial_port: \"/dev/ttyACM0\""));
    // No dead blocks: the REST port lives in the API's own config, not a
    // retired scripting block, and recording is not a video key.
    assert!(!cfg.contains("scripting:"));
    assert!(!cfg.contains("rest_api:"));
    assert!(!cfg.contains("record:"));
    // No retired cloud blocks: the node is local-first.
    assert!(!cfg.contains("server:"));
    assert!(!cfg.contains("pairing:"));
    assert!(!cfg.contains("cloud_relay_url"));
    // Video defaults present.
    assert!(cfg.contains("bitrate_kbps: 4000"));
    // Install-honesty default: the aux lane enabled, so a fresh install is
    // not inert by default. A drone carries no injector arbitration.
    assert!(cfg.contains("aux_enable: true"));
    // The unrestricted region default.
    assert!(cfg.contains("mode: \"unrestricted\""));
    assert!(cfg.contains("region: null"));
}

#[test]
fn default_config_empty_fc_port_is_blank_string() {
    let cfg = default_config_yaml(
        "abcd1234",
        "ados-abcd1234",
        "ground_station",
        "",
        Some("US"),
        "2026-07-04T00:00:00Z",
    );
    assert!(cfg.contains("source: \"auto\"\n  serial_port: \"\""));
    assert!(cfg.contains("profile: \"ground_station\""));
    // A pinned region.
    assert!(cfg.contains("mode: \"region\""));
    assert!(cfg.contains("region: \"US\""));
    assert!(cfg.contains("ack_at: \"2026-07-04T00:00:00Z\""));
}

#[test]
fn default_config_links_the_configuration_page() {
    let cfg = default_config_yaml("abcd1234", "n", "drone", "", None, "");
    assert!(cfg.contains("# Docs: https://docs.altnautica.com/drone-agent/configuration\n"));
}

#[test]
fn no_cloud_keys_in_template() {
    for profile in ["drone", "ground_station", "visor"] {
        let cfg = default_config_yaml("abcd1234", "n", profile, "", None, "");
        assert!(!cfg.contains("mqtt"), "{profile}");
        assert!(!cfg.contains("convex"), "{profile}");
        assert!(!cfg.contains("beacon"), "{profile}");
    }
}

#[test]
fn drone_template_has_no_injector_arbitration() {
    let drone = default_config_yaml("abcd1234", "n", "drone", "", None, "");
    assert!(!drone.contains("injector_arbitration"));
    let visor = default_config_yaml("abcd1234", "n", "visor", "", None, "");
    assert!(!visor.contains("injector_arbitration"));
    assert!(visor.contains("profile: \"visor\""));
    // A panel profile auto-detects its display; everything else gets none.
    assert_eq!(default_display_arg("visor"), "auto");
    assert_eq!(default_display_arg("ground_station"), "auto");
    assert_eq!(default_display_arg("drone"), "none");
    let gs = default_config_yaml("abcd1234", "n", "ground_station", "", None, "");
    let parsed: serde_norway::Value = serde_norway::from_str(&gs).unwrap();
    assert_eq!(
        parsed["mavlink"]["injector_arbitration"].as_bool(),
        Some(true)
    );
    assert_eq!(parsed["mavlink"]["component_id"].as_u64(), Some(191));
    let parsed: serde_norway::Value = serde_norway::from_str(&drone).unwrap();
    assert_eq!(parsed["mavlink"]["component_id"].as_u64(), Some(191));
}

#[test]
fn regulatory_block_defaults_to_unrestricted_and_pins_on_demand() {
    let free = regulatory_block(None, "");
    assert!(free.contains("mode: \"unrestricted\""));
    assert!(free.contains("region: null"));
    // The default note is honest: it never claims compliance.
    assert!(free.to_lowercase().contains("responsible"));
    assert!(!free.to_lowercase().contains("compliant"));

    let pinned = regulatory_block(Some("IN"), "2026-07-04T10:00:00Z");
    assert!(pinned.contains("mode: \"region\""));
    assert!(pinned.contains("region: \"IN\""));
    assert!(pinned.contains("ack_operator: \"installer\""));
    assert!(pinned.contains("ack_at: \"2026-07-04T10:00:00Z\""));
}

#[test]
fn cutover_note_is_native_only_for_every_plane() {
    let body = cutover_note_body();
    // Every plane is native-only now: no fallback flag of any kind may
    // appear in the operator note (the mesh relay/receiver fallback was
    // the last one, and it is gone).
    assert!(!body.contains("/etc/ados/wfb-python-fallback"));
    assert!(!body.contains("/etc/ados/groundlink-python-fallback"));
    assert!(!body.contains("python-fallback"));
    assert!(!body.contains("ados-wfb-rx"));
    // It must state the services run native binaries.
    assert!(body.to_lowercase().contains("native"));
    // No stale rust-enabled opt-in flag should leak into the operator note.
    assert!(!body.contains("rust-enabled"));
}

#[test]
fn profile_conf_body_is_yaml_line() {
    assert_eq!(
        profile_conf_body("ground_station", "edge", None),
        "profile: ground_station\nchannel: edge\n"
    );
}
