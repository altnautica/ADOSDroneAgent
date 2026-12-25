//! The unit table and the shipped unit files name exactly the same units.

use std::collections::BTreeSet;
use std::path::Path;

use ados_protocol::units::{
    find, role_unit_count, role_unit_names, Install, AGENT_TARGET, RETIRED, UNITS,
};

fn shipped() -> BTreeSet<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/systemd");
    std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "ados.slice" && name != AGENT_TARGET)
        .collect()
}

#[test]
fn units_are_exactly_the_shipped_unit_files() {
    let table: BTreeSet<String> = UNITS.iter().map(|u| u.name.to_string()).collect();
    assert_eq!(table.len(), UNITS.len(), "a unit is listed twice");
    assert_eq!(table, shipped(), "UNITS drifted from data/systemd");
}

/// `wanted_by` is the unit file's `[Install] WantedBy=`, so the enable lists
/// never name a unit `systemctl enable` has nothing to link for.
#[test]
fn wanted_by_matches_each_unit_files_install_section() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/systemd");
    for u in UNITS {
        let body = std::fs::read_to_string(dir.join(u.name))
            .unwrap_or_else(|e| panic!("read {}: {e}", u.name));
        let shipped = body
            .lines()
            .find_map(|l| l.trim().strip_prefix("WantedBy="))
            .map(str::trim);
        assert_eq!(u.wanted_by, shipped, "{}", u.name);
        // A unit the supervisor manages is never pulled up with it.
        if u.category.is_some() {
            assert_ne!(u.wanted_by, Some("ados-supervisor.service"), "{}", u.name);
        }
    }
}

#[test]
fn no_retired_unit_is_shipped() {
    let shipped = shipped();
    for unit in RETIRED {
        assert!(!shipped.contains(*unit), "{unit} is retired but shipped");
    }
}

#[test]
fn names_are_unique_service_files() {
    for u in UNITS {
        assert!(u.name.starts_with("ados-") && u.name.ends_with(".service"));
        assert!(
            !RETIRED.contains(&u.name),
            "{} is shipped and retired",
            u.name
        );
    }
}

#[test]
fn find_accepts_the_stem_and_the_file_name() {
    assert_eq!(find("ados-wfb").unwrap().name, "ados-wfb.service");
    assert_eq!(find("ados-wfb.service").unwrap().stem(), "ados-wfb");
    assert!(find("ados-radio").is_none());
}

#[test]
fn role_sets_follow_the_table() {
    const RELAY: [&str; role_unit_count(Some("relay"))] = role_unit_names(Some("relay"));
    assert_eq!(RELAY, ["ados-batman.service", "ados-wfb-relay.service"]);
    const ALL: [&str; role_unit_count(None)] = role_unit_names(None);
    assert_eq!(
        ALL,
        [
            "ados-wfb-rx.service",
            "ados-batman.service",
            "ados-wfb-relay.service",
            "ados-wfb-receiver.service",
        ]
    );
}

#[test]
fn profile_and_install_rules_hold() {
    for u in UNITS {
        // A per-profile enable or a teardown needs a profile to act on.
        if u.install == Install::Profile || u.teardown {
            assert!(!u.profiles.is_empty(), "{}", u.name);
        }
        // Role ownership only exists on a ground station.
        if !u.roles.is_empty() {
            assert_eq!(u.profiles, ["ground_station"], "{}", u.name);
        }
    }
}

#[test]
fn visor_unit_set() {
    use ados_protocol::units::{units_for_profile, HostKind};
    let names: Vec<&str> = units_for_profile("visor", HostKind::Appliance)
        .map(|u| u.name)
        .collect();
    for want in [
        "ados-vision.service",
        "ados-video.service",
        "ados-mavlink.service",
        "ados-hostapd.service",
        "ados-dnsmasq-gs.service",
        "ados-oled.service",
        "ados-oled-i2c.service",
        "ados-input.service",
        "ados-pic.service",
        "ados-uplink-router.service",
        "ados-control.service",
        "ados-clock.service",
        "ados-sensorhub.service",
        "ados-gnss.service",
    ] {
        assert!(names.contains(&want), "visor lacks {want}");
    }
    for name in &names {
        assert!(!name.starts_with("ados-wfb"), "visor gets {name}");
    }
    for gone in [
        "ados-crsf.service",
        "ados-swarmbus.service",
        "ados-tunnel-config.service",
        "ados-batman.service",
        "ados-kiosk.service",
        "ados-mediamtx-gs.service",
        "ados-mesh-pairing.service",
        "ados-setup-captive.service",
    ] {
        assert!(!names.contains(&gone), "visor gets {gone}");
    }
}

/// The last value of `key=` in a unit file, as systemd keeps the last one.
fn directive<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    body.lines()
        .filter_map(|l| l.trim().strip_prefix(prefix.as_str()).map(str::trim))
        .next_back()
}

#[test]
fn a_unit_that_exits_zero_when_done_is_not_restarted_for_it() {
    // A unit whose process exits 0 to say "nothing to run" or "done" must not
    // have that exit restarted: `Restart=always` with no
    // `RestartPreventExitStatus=0` respawns it every `RestartSec=` forever.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/systemd");
    let mut checked = 0usize;
    for u in UNITS.iter().filter(|u| u.idle_ok || u.self_terminating) {
        let path = dir.join(u.name);
        let body = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let restart = directive(&body, "Restart").unwrap_or("no");
        let prevents_zero = directive(&body, "RestartPreventExitStatus")
            .is_some_and(|v| v.split_whitespace().any(|s| s == "0"));
        assert!(
            !matches!(restart, "always" | "on-success") || prevents_zero,
            "{} exits 0 when it has nothing to do but Restart={restart} restarts that exit",
            u.name
        );
        // An idle exit is told apart from a death by the prevent list, so the
        // supervisor can park it instead of counting a crash.
        if u.idle_ok {
            assert!(
                prevents_zero,
                "{} is idle_ok without RestartPreventExitStatus=0",
                u.name
            );
        }
        checked += 1;
    }
    assert!(checked > 0);
}

#[test]
fn the_optional_oled_panel_parks_when_no_panel_answers() {
    let u = ados_protocol::units::find("ados-oled-i2c.service").expect("oled unit");
    assert!(
        u.idle_ok,
        "a board with no panel exits 0; that is idle, not a crash"
    );
}

#[test]
fn the_vision_engine_can_be_restarted_from_the_api() {
    // The cockpit's "Turn on vision" and "Restart vision" call the restart route.
    let u = ados_protocol::units::find("ados-vision").expect("vision unit");
    assert!(u.api_restartable);
}

#[test]
fn the_net_daemon_owns_wifi_on_ground_station_and_visor_only() {
    use ados_protocol::units::{net_daemon_owns_wifi, HostKind};
    for p in ["ground_station", "ground-station", "visor"] {
        assert!(net_daemon_owns_wifi(p, HostKind::Appliance), "{p}");
    }
    for p in ["drone", "workstation", "compute", "unknown"] {
        assert!(!net_daemon_owns_wifi(p, HostKind::Appliance), "{p}");
    }
    // A personal computer's Wi-Fi is the owner's: the control surface serves the
    // Wi-Fi command socket itself rather than handing it to the uplink daemon.
    for p in ["ground_station", "visor"] {
        assert!(!net_daemon_owns_wifi(p, HostKind::Personal), "{p}");
    }
}
