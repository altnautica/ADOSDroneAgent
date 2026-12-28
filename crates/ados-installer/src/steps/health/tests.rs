use super::control::{parse_unit_sample, UnitSample};
use super::*;

/// These cases pin the appliance gate, the one every shipped board runs.
const HOST: ados_protocol::host_kind::HostKind = ados_protocol::host_kind::HostKind::Appliance;

fn sample(state: &str, n_restarts: u64, active_enter: u64) -> UnitSample {
    UnitSample {
        state: state.to_string(),
        n_restarts: Some(n_restarts),
        active_enter: Some(active_enter),
    }
}

#[test]
fn the_control_wait_is_bounded_and_names_the_last_state() {
    // A unit that comes up on the third poll and stays up settles after the
    // window, without sleeping out the rest of the bound.
    let mut probes = 0;
    let mut sleeps = 0;
    let up = wait_until_settled(
        || {
            probes += 1;
            match probes {
                1 => sample("inactive", 0, 0),
                2 => sample("activating", 0, 0),
                _ => sample("active", 0, 100),
            }
        },
        20,
        3,
        || sleeps += 1,
    );
    assert_eq!(up, Ok(()));
    assert_eq!(probes, 5);
    assert_eq!(sleeps, 4);

    // A unit that never comes up stops after the bound, and the miss carries
    // what systemd last reported rather than a bare timeout.
    let mut probes = 0;
    let down = wait_until_settled(
        || {
            probes += 1;
            sample("failed", 0, 0)
        },
        5,
        3,
        || {},
    );
    assert_eq!(down, Err("failed".to_string()));
    assert_eq!(probes, 5);
}

/// The bench upgrade of 2026-11-28: an `ados-control` that exits 1 at once
/// read `active` between `Restart=always` cycles and passed this check.
#[test]
fn a_crash_looping_control_front_never_settles() {
    // Every read lands in a fresh `active` moment, one restart later.
    let mut n = 0;
    let flapping = wait_until_settled(
        || {
            n += 1;
            sample("active", n, n * 3_000_000)
        },
        10,
        3,
        || {},
    );
    assert_eq!(flapping, Err("crash-looping".to_string()));

    // Reads alternate between `active` and the auto-restart wait.
    let mut n = 0;
    let looping = wait_until_settled(
        || {
            n += 1;
            if n % 2 == 0 {
                sample("activating", n, 0)
            } else {
                sample("active", n, n)
            }
        },
        10,
        3,
        || {},
    );
    assert_eq!(looping, Err("crash-looping".to_string()));

    // A restart counted with an unchanged activation time (no
    // ActiveEnterTimestamp on this systemd) still resets the window.
    let mut n = 0;
    let counted = wait_until_settled(
        || {
            n += 1;
            UnitSample {
                state: "active".to_string(),
                n_restarts: Some(n),
                active_enter: None,
            }
        },
        6,
        3,
        || {},
    );
    assert_eq!(counted, Err("crash-looping".to_string()));
}

#[test]
fn the_unit_sample_parses_systemctl_show() {
    let s = parse_unit_sample(
        "ActiveState=active\nNRestarts=7\nActiveEnterTimestampMonotonic=123456\n",
    );
    assert_eq!(s, sample("active", 7, 123456));
    // A systemd without NRestarts reports none rather than zero.
    let old = parse_unit_sample("ActiveState=failed\nNRestarts=\n");
    assert_eq!(old.state, "failed");
    assert_eq!(old.n_restarts, None);
    assert_eq!(old.active_enter, None);
}

#[test]
fn drone_expects_only_the_supervisor() {
    let units = expected_profile_units("drone", HOST, false);
    assert_eq!(units, &["ados-supervisor.service"]);
}

#[test]
fn ground_station_expects_the_receive_and_ap_set() {
    let units = expected_profile_units("ground_station", HOST, false);
    assert!(units.contains(&"ados-supervisor.service"));
    assert!(units.contains(&"ados-wfb-rx.service"));
    assert!(units.contains(&"ados-dnsmasq-gs.service"));
    assert!(units.contains(&"ados-setup-captive.service"));
}

#[test]
fn a_personal_ground_station_expects_an_access_point_only_with_a_hotspot() {
    use ados_protocol::host_kind::HostKind;
    let with_hotspot = expected_profile_units("ground_station", HostKind::Personal, true);
    assert!(with_hotspot.contains(&"ados-dnsmasq-gs.service"));
    assert!(!with_hotspot.contains(&"ados-setup-captive.service"));
    let units = expected_profile_units("ground_station", HostKind::Personal, false);
    assert!(units.contains(&"ados-supervisor.service"));
    assert!(units.contains(&"ados-wfb-rx.service"));
    // The gate must never demand a unit a personal install does not create, or
    // every laptop install reports degraded.
    for absent in [
        "ados-dnsmasq-gs.service",
        "ados-setup-captive.service",
        "ados-kiosk.service",
        "ados-oled.service",
    ] {
        assert!(!units.contains(&absent), "{absent}");
    }
}

#[test]
fn no_profile_expects_a_retired_or_hardware_gated_unit() {
    // A retired unit is pruned before the gate runs, and the Hailo sidecar
    // is inactive on a board without the accelerator, so expecting either
    // would fail a healthy install.
    for profile in ["drone", "ground_station", "workstation", "compute", "visor"] {
        let units = expected_profile_units(profile, HOST, false);
        for unit in crate::steps::systemd::RETIRED_UNITS {
            assert!(!units.contains(unit), "{profile} expects retired {unit}");
        }
        assert!(
            !units.contains(&"ados-vision-hailo.service"),
            "{profile} expects the hardware-gated hailo sidecar"
        );
    }
}

#[test]
fn missing_hard_binaries_reports_only_absent_hard_gates() {
    // Pretend every binary is present → no misses.
    let none = missing_hard_binaries("drone", |_| true);
    assert!(none.is_empty());

    // Pretend ados-video is absent (a Hard gate on the drone profile) but
    // everything else present → exactly that one is reported.
    let one = missing_hard_binaries("drone", |dest| dest != "/opt/ados/bin/ados-video");
    assert_eq!(one, vec!["ados-video"]);

    // A best-effort binary being absent must NOT be reported (e.g. ados-tui).
    let beste = missing_hard_binaries("drone", |dest| dest != "/opt/ados/bin/ados-tui");
    assert!(
        beste.is_empty(),
        "best-effort miss must not flag the health gate"
    );

    // All Hard gates absent → all of them reported (drone Hard set:
    // supervisor, MAVLink router, video, vision).
    let all = missing_hard_binaries("drone", |_| false);
    for svc in [
        "ados-supervisor",
        "ados-mavlink-router",
        "ados-video",
        "ados-vision",
    ] {
        assert!(
            all.contains(&svc),
            "{svc} (Hard) must be flagged when absent"
        );
    }
    // ados-radio is best-effort on drone → must not appear.
    assert!(!all.contains(&"ados-radio"));
}

#[test]
fn default_radio_binary_is_profile_specific_and_gated() {
    // All present → no miss on either profile.
    assert!(missing_default_radio_binary("drone", |_| true).is_none());
    assert!(missing_default_radio_binary("ground_station", |_| true).is_none());

    // Drone default unit binary missing → ados-radio reported.
    let drone = missing_default_radio_binary("drone", |dest| dest != "/opt/ados/bin/ados-radio");
    assert_eq!(drone, Some("/opt/ados/bin/ados-radio"));

    // Ground-station default unit binary missing → ados-groundlink reported.
    let gs = missing_default_radio_binary("ground_station", |dest| {
        dest != "/opt/ados/bin/ados-groundlink"
    });
    assert_eq!(gs, Some("/opt/ados/bin/ados-groundlink"));

    // The drone never gates on the groundlink binary, and the ground station
    // never gates on the radio binary (each profile checks only its own unit).
    assert!(
        missing_default_radio_binary("drone", |dest| dest != "/opt/ados/bin/ados-groundlink")
            .is_none()
    );
    assert!(missing_default_radio_binary("ground_station", |dest| dest
        != "/opt/ados/bin/ados-radio")
    .is_none());

    // A profile with no WFB radio has no default WFB unit binary to gate on.
    assert!(missing_default_radio_binary("workstation", |_| false).is_none());
    assert!(missing_default_radio_binary("visor", |_| false).is_none());
}

#[test]
fn display_binaries_gated_on_the_panel_marker() {
    // No panel bound → the display binaries never gate the install, even
    // when both are absent (the units are a clean no-op there).
    assert!(missing_default_display_binaries(|| false, |_| false).is_empty());

    // Panel bound + both present → no miss.
    assert!(missing_default_display_binaries(|| true, |_| true).is_empty());

    // Panel bound + the render daemon missing → exactly that one reported.
    let one =
        missing_default_display_binaries(|| true, |dest| dest != "/opt/ados/bin/ados-display");
    assert_eq!(one, vec!["/opt/ados/bin/ados-display"]);

    // Panel bound + both missing → both reported.
    let both = missing_default_display_binaries(|| true, |_| false);
    assert_eq!(
        both,
        vec![
            "/opt/ados/bin/ados-display",
            "/opt/ados/bin/ados-display-probe"
        ]
    );
}

#[test]
fn radio_stack_set_covers_the_bind_protocol() {
    // The bind FSM tools + artifacts the auto-pair path needs at boot.
    assert!(RADIO_BINS.contains(&"wfb_keygen"));
    assert!(RADIO_BINS.contains(&"wfb-server"));
    assert!(BIND_ARTIFACTS.contains(&"/etc/bind.key"));
    assert!(BIND_ARTIFACTS.contains(&"/etc/bind.yaml"));
}

#[test]
fn wifibroadcast_template_checked_in_both_unit_dirs() {
    // Both the deployed drop-in dir and the packaged unit dir are searched
    // so a template in either location satisfies the gate.
    assert!(WIFIBROADCAST_UNIT_DIRS.contains(&"/etc/systemd/system"));
    assert!(WIFIBROADCAST_UNIT_DIRS.contains(&"/usr/lib/systemd/system"));
}

#[test]
fn missing_hard_binaries_respects_profile() {
    // ados-groundlink is best-effort + ground-only; ados-supervisor is Hard +
    // every profile. On the GS profile with everything absent, the supervisor
    // (Hard) shows, ados-groundlink (best-effort) does not, ados-video
    // (drone-only) does not.
    let gs = missing_hard_binaries("ground_station", |_| false);
    assert!(gs.contains(&"ados-supervisor"));
    assert!(!gs.contains(&"ados-groundlink"));
    assert!(!gs.contains(&"ados-video"));
}

#[test]
fn every_profile_is_held_to_exactly_the_hard_binaries_it_fetches() {
    // Health and fetch share one catalog: with everything absent, each
    // profile is flagged for its own Hard binaries and nothing else. A
    // workstation or compute node fetches no MAVLink router, so a missing
    // one must not fail its install; a drone, ground station or visor runs
    // the router as its sole FC / sensor-hub path, so a missing one must.
    for profile in ["drone", "ground_station", "workstation", "compute", "visor"] {
        let missing = missing_hard_binaries(profile, |_| false);
        let fetched_hard: Vec<&str> = binaries::for_profile(profile)
            .into_iter()
            .filter(|b| b.gate == Gate::Hard)
            .map(|b| b.service)
            .collect();
        assert_eq!(missing, fetched_hard, "{profile}");
        assert!(missing.contains(&"ados-supervisor"), "{profile}");
        let router = missing.contains(&"ados-mavlink-router");
        let runs_router = matches!(profile, "drone" | "ground_station" | "visor");
        assert_eq!(router, runs_router, "{profile}: router gate");
    }
    // Everything a workstation fetches is present → a healthy install,
    // with no router on disk at all.
    let ws_dests: Vec<&str> = binaries::for_profile("workstation")
        .into_iter()
        .map(|b| b.dest)
        .collect();
    assert!(missing_hard_binaries("workstation", |d| ws_dests.contains(&d)).is_empty());
}

#[test]
fn mediamtx_only_asserted_where_the_installer_fetches_it() {
    // Non-video profiles never get mediamtx, so its absence is no failure.
    for profile in ["workstation", "compute"] {
        assert!(!mediamtx_missing(profile, || false), "{profile}");
    }
    // Video profiles still record the miss, and not when present.
    for profile in ["drone", "ground_station", "visor"] {
        assert!(mediamtx_missing(profile, || false), "{profile}");
        assert!(!mediamtx_missing(profile, || true), "{profile}");
    }
    // The gate follows the fetch catalog for every profile.
    for profile in ados_protocol::contracts::PROFILES {
        assert_eq!(
            mediamtx_missing(profile, || false),
            crate::binaries::profile_ships(profile, "mediamtx")
        );
    }
}

/// Script camera-state reads: each `(state, pipeline_state, reason)`, `None`
/// for no fresh reading; the last entry repeats.
fn reads(
    script: &[Option<(&str, &str, Option<&str>)>],
) -> impl FnMut() -> Option<(String, String, Option<String>)> {
    let script: Vec<_> = script
        .iter()
        .map(|r| r.map(|(s, p, why)| (s.to_string(), p.to_string(), why.map(str::to_string))))
        .collect();
    let mut i = 0;
    move || {
        let r = script[i.min(script.len() - 1)].clone();
        i += 1;
        r
    }
}

#[test]
fn a_pipeline_that_reaches_streaming_passes() {
    let script = [
        None,
        Some(("present", "starting", None)),
        Some(("present", "streaming", None)),
    ];
    assert_eq!(
        runtime::video_verdict(reads(&script), 30, || {}),
        runtime::VideoVerdict::Streaming
    );
}

#[test]
fn a_rig_with_no_camera_is_not_a_video_failure() {
    let script = [Some(("missing", "unknown", None))];
    assert_eq!(
        runtime::video_verdict(reads(&script), 30, || {}),
        runtime::VideoVerdict::NoCamera
    );
}

#[test]
fn a_persistent_pipeline_error_is_named_with_its_reason() {
    let script = [Some((
        "present",
        "error",
        Some("encoder_spawn_failed: Operation not permitted"),
    ))];
    assert_eq!(
        runtime::video_verdict(reads(&script), 30, || {}),
        runtime::VideoVerdict::Error("encoder_spawn_failed: Operation not permitted".into())
    );
}

#[test]
fn the_previous_run_s_error_does_not_decide_when_the_new_run_streams() {
    // The sidecar the restarted service replaces can still read once.
    let script = [
        Some(("present", "error", Some("old"))),
        Some(("present", "starting", None)),
        Some(("present", "streaming", None)),
    ];
    assert_eq!(
        runtime::video_verdict(reads(&script), 30, || {}),
        runtime::VideoVerdict::Streaming
    );
}

#[test]
fn a_pipeline_that_never_streams_reports_its_last_state() {
    let mut sleeps = 0;
    let script = [Some(("present", "starting", None))];
    assert_eq!(
        runtime::video_verdict(reads(&script), 30, || sleeps += 1),
        runtime::VideoVerdict::NotStreaming("starting".into())
    );
    assert_eq!(sleeps, 29);
    assert_eq!(
        runtime::video_verdict(reads(&[None]), 3, || {}),
        runtime::VideoVerdict::NotStreaming("absent".into())
    );
}

#[test]
fn failed_units_are_read_off_the_plain_listing() {
    let out = "ados-plugin-x.service loaded failed failed ADOS plugin x\n";
    assert_eq!(runtime::failed_unit_names(out), ["ados-plugin-x.service"]);
    assert!(runtime::failed_unit_names("").is_empty());
}

#[test]
fn only_access_point_interfaces_count_as_a_running_hotspot() {
    let iw = "phy#1\n\tInterface wlan1\n\t\ttype AP\n\t\tchannel 36 (5180 MHz)\n\
              phy#0\n\tInterface wlan0\n\t\ttype managed\n\tInterface wlan0ap\n\t\ttype AP/VLAN\n";
    assert_eq!(runtime::access_points(iw), 1);
    assert_eq!(runtime::access_points(""), 0);
}
