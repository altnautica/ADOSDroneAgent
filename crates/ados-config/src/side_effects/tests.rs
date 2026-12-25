use super::*;
use serde_json::json;
use std::cell::RefCell;

fn run_with(old: Value, new: Value, etc: &Path) -> (SideEffectReport, Vec<String>) {
    let calls = RefCell::new(Vec::new());
    let run = |p: &str, a: &[&str]| {
        calls.borrow_mut().push(format!("{p} {}", a.join(" ")));
        true
    };
    let report = apply(&old, &new, etc, &run);
    (report, calls.into_inner())
}

fn crsf(fields: Value) -> Value {
    json!({ "radio": { "crsf": fields } })
}

#[test]
fn lora_marker_follows_enabled_and_a_country_change_reloads_the_lane() {
    let etc = tempfile::tempdir().unwrap();
    let on = json!({"lora": {"enabled": true}});
    let (report, calls) = run_with(json!({}), on.clone(), etc.path());
    assert!(etc.path().join("lora-enabled").exists());
    assert_eq!(report.markers_changed, vec!["lora-enabled"]);
    assert_eq!(
        calls,
        vec!["systemctl --no-block reload-or-restart ados-lora.service"]
    );
    let moved = json!({"lora": {"enabled": true}, "network": {"regulatory": {"region": "DE"}}});
    let (_, calls) = run_with(on.clone(), moved, etc.path());
    assert_eq!(
        calls,
        vec!["systemctl --no-block reload-or-restart ados-lora.service"]
    );
    let (_, calls) = run_with(on, json!({"lora": {"enabled": false}}), etc.path());
    assert!(!etc.path().join("lora-enabled").exists());
    assert_eq!(calls, vec!["systemctl --no-block stop ados-lora.service"]);
}

#[test]
fn crsf_enable_creates_marker() {
    let etc = tempfile::tempdir().unwrap();
    let on = crsf(json!({"enabled": true}));
    let (report, calls) = run_with(json!({}), on.clone(), etc.path());
    assert!(etc.path().join("crsf-enabled").exists());
    assert_eq!(report.markers_changed, vec!["crsf-enabled"]);
    assert_eq!(
        calls,
        vec!["systemctl --no-block reload-or-restart ados-crsf.service"]
    );
    // Turning the lane off stops the unit: a reload would leave it resident,
    // since systemd never re-checks the marker condition of a running unit.
    let (_, calls) = run_with(on, crsf(json!({"enabled": false})), etc.path());
    assert!(!etc.path().join("crsf-enabled").exists());
    assert_eq!(calls, vec!["systemctl --no-block stop ados-crsf.service"]);
    // A slice edit while the lane stays off keeps it stopped.
    let (_, calls) = run_with(
        crsf(json!({"enabled": false})),
        crsf(json!({"enabled": false, "packet_rate_hz": 250})),
        etc.path(),
    );
    assert_eq!(calls, vec!["systemctl --no-block stop ados-crsf.service"]);
}

#[test]
fn sharing_the_node_restarts_what_reads_it_under_either_service_manager() {
    let etc = tempfile::tempdir().unwrap();
    let calls = |launchd: Option<u32>, old: bool, new: bool| {
        let issued = RefCell::new(Vec::new());
        let run = |p: &str, a: &[&str]| {
            issued.borrow_mut().push(format!("{p} {}", a.join(" ")));
            true
        };
        let host = |on: bool| json!({"host": {"share_on_lan": on}});
        apply_on(launchd, &host(old), &host(new), etc.path(), &run);
        issued.into_inner()
    };
    assert_eq!(
        calls(Some(501), false, true),
        ["launchctl kickstart -k gui/501/co.ados.control"]
    );
    assert_eq!(
        calls(None, false, true),
        [
            "systemctl --no-block try-restart ados-control.service",
            "systemctl --no-block try-restart ados-mediamtx-gs.service",
        ]
    );
    assert!(calls(Some(501), true, true).is_empty());
}

#[test]
fn an_unrelated_write_kicks_nothing() {
    let etc = tempfile::tempdir().unwrap();
    let old = json!({"agent": {"name": "a"}});
    let new = json!({"agent": {"name": "b"}});
    let (report, calls) = run_with(old, new, etc.path());
    assert!(calls.is_empty());
    assert_eq!(report, SideEffectReport::default());
}

#[test]
fn the_router_restarts_only_on_its_view() {
    let etc = tempfile::tempdir().unwrap();
    let lane = |extra: Value| {
        let mut f = json!({"enabled": true, "mode": "mavlink", "packet_rate_hz": 150});
        let fields = f.as_object_mut().unwrap();
        fields.extend(extra.as_object().unwrap().clone());
        crsf(f)
    };
    let rate = lane(json!({"packet_rate_hz": 250}));
    let (_, calls) = run_with(lane(json!({})), rate, etc.path());
    assert!(!calls.iter().any(|c| c.contains("ados-mavlink")));
    let wifi = lane(json!({"mavlink_transport": "backpack_wifi"}));
    let (_, calls) = run_with(lane(json!({})), wifi, etc.path());
    let router = "systemctl --no-block try-restart ados-mavlink.service";
    assert!(calls.iter().any(|c| c == router));
    // A changed RC module port changes the router's FC exclusion set.
    let modules =
        lane(json!({"modules": [{"id": "m1", "port": "/dev/ttyACM1", "role": "autonomy"}]}));
    let (_, calls) = run_with(lane(json!({})), modules, etc.path());
    assert!(calls.iter().any(|c| c == router));
}

#[test]
fn tunnel_and_hotspot_markers_follow_their_slices() {
    let etc = tempfile::tempdir().unwrap();
    let doc = |hotspot: bool| {
        json!({
            "radio": {"tunnel": {"enabled": true}},
            "network": {"hotspot": {"enabled": hotspot}},
        })
    };
    let (_, calls) = run_with(json!({}), doc(true), etc.path());
    assert!(etc.path().join("tunnel-enabled").exists());
    assert!(etc.path().join("hotspot-enabled").exists());
    for kick in [
        "systemctl --no-block reload-or-restart ados-tunnel-config.service",
        "systemctl --no-block reload-or-restart ados-dnsmasq-gs.service",
    ] {
        assert!(calls.iter().any(|c| c == kick), "{kick}");
    }
    let (_, calls) = run_with(doc(true), doc(false), etc.path());
    assert!(!etc.path().join("hotspot-enabled").exists());
    assert_eq!(
        calls,
        vec![
            "systemctl --no-block try-restart ados-hostapd.service",
            "systemctl --no-block reset-failed ados-dnsmasq-gs.service",
            "systemctl --no-block stop ados-dnsmasq-gs.service",
        ]
    );
}

#[test]
fn remote_access_posture_enables_disables_and_refuses_foreign_units() {
    let etc = tempfile::tempdir().unwrap();
    let remote = |provider: &str, enabled: bool, unit: &str| {
        json!({"remote_access": {
            "provider": provider,
            "cloudflare": {"enabled": enabled, "service_name": unit},
        }})
    };
    let on = remote("cloudflare", true, "cloudflared");
    let (_, calls) = run_with(json!({}), on.clone(), etc.path());
    assert_eq!(calls, vec!["systemctl --no-block enable --now cloudflared"]);
    let off = remote("none", true, "cloudflared");
    let (_, calls) = run_with(on.clone(), off, etc.path());
    assert_eq!(
        calls,
        vec!["systemctl --no-block disable --now cloudflared"]
    );
    let renamed = remote("cloudflare", true, "cloudflared-b");
    let (_, calls) = run_with(on, renamed, etc.path());
    assert_eq!(
        calls,
        vec![
            "systemctl --no-block disable --now cloudflared",
            "systemctl --no-block enable --now cloudflared-b",
        ]
    );
    let foreign = remote("cloudflare", true, "sshd");
    let (report, calls) = run_with(json!({}), foreign, etc.path());
    assert!(calls.is_empty());
    assert_eq!(report.failures.len(), 1);
    assert!(!tunnel_unit_allowed("cloudflared;rm"));
    assert!(tunnel_unit_allowed("cloudflared-tunnel.service"));
}

#[test]
fn sensorhub_marker_mirrors_an_explicit_transport() {
    let etc = tempfile::tempdir().unwrap();
    let hub = |transport: &str| json!({"sensors": {"hub": {"transport": transport}}});
    let marker = etc.path().join("sensorhub-enabled");
    let kick = vec!["systemctl --no-block reload-or-restart ados-sensorhub.service"];

    let (report, calls) = run_with(json!({}), hub("serial:/dev/ttyACM0"), etc.path());
    assert!(marker.exists());
    assert_eq!(report.markers_changed, vec!["sensorhub-enabled"]);
    assert_eq!(calls, kick);

    // Explicit to explicit keeps the marker and kicks the unit.
    let (report, calls) = run_with(
        hub("serial:/dev/ttyACM0"),
        hub("tcp:192.168.1.50:7600"),
        etc.path(),
    );
    assert!(marker.exists());
    assert!(report.markers_changed.is_empty());
    assert_eq!(calls, kick);

    // Back to auto removes the marker but never stops the unit: auto still
    // runs it when a hub is attached.
    let (report, calls) = run_with(hub("tcp:192.168.1.50:7600"), hub("auto"), etc.path());
    assert!(!marker.exists());
    assert_eq!(report.markers_changed, vec!["sensorhub-enabled"]);
    assert_eq!(calls, kick);

    // An edit elsewhere in the slice kicks; an unchanged slice does not.
    let rate = json!({"sensors": {"hub": {"transport": "auto", "imu_odr_hz": 2000}}});
    let (_, calls) = run_with(hub("auto"), rate.clone(), etc.path());
    assert_eq!(calls, kick);
    let (_, calls) = run_with(rate.clone(), rate, etc.path());
    assert!(calls.is_empty());
}

#[test]
fn sensorhub_transport_explicit_reads_only_named_transports() {
    assert!(sensorhub_transport_explicit("serial:/dev/ttyACM0"));
    assert!(sensorhub_transport_explicit(" tcp:127.0.0.1:7600 "));
    assert!(!sensorhub_transport_explicit("auto"));
    assert!(!sensorhub_transport_explicit("serial:"));
    assert!(!sensorhub_transport_explicit("tcp: "));
    assert!(!sensorhub_transport_explicit(""));
}

#[test]
fn links_dropped_names_the_link_units_and_touches_nothing() {
    let etc = tempfile::tempdir().unwrap();
    let dropped =
        |launchd, old: &Value, new: &Value| links_dropped_on(launchd, old, new, etc.path());
    let off = crsf(json!({"enabled": false}));
    let on = crsf(json!({"enabled": true, "device": "/dev/ttyACM1"}));
    assert_eq!(
        dropped(None, &off, &on),
        ["ados-crsf.service", "ados-mavlink.service"]
    );
    assert!(!etc.path().join("crsf-enabled").exists(), "a dry run");

    // `reset-failed` clears a record; only the restart and the stop count.
    let hotspot = |on: bool| json!({"network": {"hotspot": {"enabled": on}}});
    let marker = etc.path().join("hotspot-enabled");
    std::fs::write(&marker, b"").unwrap();
    assert_eq!(
        dropped(None, &hotspot(true), &hotspot(false)),
        ["ados-hostapd.service", "ados-dnsmasq-gs.service"]
    );
    assert!(marker.exists(), "a dry run");
    std::fs::remove_file(&marker).unwrap();

    let shared = |on: bool| json!({"host": {"share_on_lan": on}});
    assert_eq!(
        dropped(None, &shared(false), &shared(true)),
        ["ados-mediamtx-gs.service"]
    );
    // On a Mac only the control front restarts, which carries no link.
    assert!(dropped(Some(501), &shared(false), &shared(true)).is_empty());

    let lora = json!({"lora": {"enabled": true}});
    assert!(dropped(None, &json!({}), &lora).is_empty());
}

#[test]
fn a_link_unit_is_known_by_either_service_managers_name() {
    let router = Some("ados-mavlink.service");
    assert_eq!(link_unit(None, "ados-mavlink.service"), router);
    assert_eq!(link_unit(Some(501), "gui/501/co.ados.mavlink"), router);
    assert_eq!(link_unit(Some(501), "gui/501/co.ados.control"), None);
    assert_eq!(link_unit(None, "cloudflared"), None);
}

/// systemd refuses to reset a unit it has not loaded; that undoes nothing.
#[test]
fn a_refused_reset_is_not_a_failure() {
    let etc = tempfile::tempdir().unwrap();
    std::fs::write(etc.path().join("hotspot-enabled"), b"").unwrap();
    let hotspot = |on: bool| json!({"network": {"hotspot": {"enabled": on}}});
    let no_reset = |_: &str, args: &[&str]| !args.contains(&"reset-failed");
    let report = apply(&hotspot(true), &hotspot(false), etc.path(), &no_reset);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let report = apply(&hotspot(false), &hotspot(true), etc.path(), &|_, _| false);
    assert_eq!(report.failures.len(), 2, "{:?}", report.failures);
}
