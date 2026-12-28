use super::*;

/// The committed route table (`docs/api-surface.md`, native section, hid-rust
/// writes included). The `ados-control` surface test fails when it drifts from
/// the table the served router registers, so it stands in for that table in the
/// edge's unit tests, which run without the domain crates.
pub(crate) fn committed_surface() -> Vec<NativeRoute> {
    const SURFACE: &str = include_str!("../../../../docs/api-surface.md");
    let mut inside = false;
    let mut rows = Vec::new();
    for line in SURFACE.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            inside = heading.starts_with("Native");
            continue;
        }
        let cells: Vec<&'static str> = line.split('|').map(str::trim).collect();
        if !inside || cells.len() < 4 || !cells[2].starts_with("`/") {
            continue;
        }
        let (method, websocket) = match cells[1] {
            "WS" => (Method::GET, true),
            m => (m.parse().expect("route table method"), false),
        };
        rows.push(NativeRoute {
            method,
            path: cells[2].trim_matches('`'),
            websocket,
            request: None,
            response: None,
        });
    }
    assert!(
        !rows.is_empty(),
        "the committed route table has no native rows"
    );
    rows
}

/// The full native table, built for this test rather than read from the
/// process-wide install, so the assertions do not depend on which router
/// another test built first.
fn table() -> NativeTable {
    NativeTable::new(committed_surface())
}

#[test]
fn every_native_route_is_native() {
    let t = table();
    for r in t.routes() {
        assert!(
            t.is_native(&r.method, r.path),
            "{} {} should be native",
            r.method,
            r.path
        );
        assert_eq!(t.classify(&r.method, r.path), RouteMode::Native);
    }
}

/// No row may use axum 0.7's `:param` form: axum 0.8 refuses it when the router
/// is built, and the matcher would read it as a literal segment.
#[test]
fn no_native_template_uses_axum_colon_param_syntax() {
    let offenders: Vec<&str> = table()
        .routes()
        .iter()
        .filter(|r| r.path.split('/').any(|s| s.starts_with(':')))
        .map(|r| r.path)
        .collect();
    assert!(offenders.is_empty(), "colon-form templates: {offenders:?}");
}

/// Removing a drone is a param route: a concrete device id must classify
/// native so the DELETE takes the native auth lane like its siblings.
#[test]
fn removing_a_drone_is_native_for_a_concrete_device_id() {
    let t = table();
    assert!(t.is_native(
        &Method::DELETE,
        "/api/v1/ground-station/fleet/members/abc123"
    ));
    assert!(t.is_native(&Method::DELETE, "/api/v1/ground-station/wfb/pair"));
    assert!(!t.is_native(
        &Method::DELETE,
        "/api/v1/ground-station/fleet/members/abc123/extra"
    ));
}

#[test]
fn unknown_and_proxied_paths_are_not_native() {
    let t = table();
    assert!(!t.is_native(&Method::GET, "/api/vision/state"));
    assert!(!t.is_native(&Method::GET, "/api/does-not-exist"));
    assert!(!t.is_native(&Method::GET, "/api/status/extra"));
    assert!(!t.is_native(&Method::GET, "/api/pairing"));
}

#[test]
fn the_wrong_method_is_not_native() {
    let t = table();
    assert!(!t.is_native(&Method::POST, "/api/status"));
    assert!(!t.is_native(&Method::GET, "/api/command"));
}

#[test]
fn param_templates_match_a_single_non_empty_segment() {
    let t = table();
    assert!(t.is_native(&Method::GET, "/api/params/RC1_MIN"));
    assert!(t.is_native(&Method::POST, "/api/services/ados-mavlink/restart"));
    assert!(!t.is_native(&Method::GET, "/api/params/"));
    assert!(!t.is_native(&Method::GET, "/api/params/a/b"));
}

#[test]
fn the_fallback_dispatch_sends_each_path_to_its_owner() {
    let t = table();
    assert_eq!(
        t.classify(&Method::GET, "/api/v1/setup/nothing-here"),
        RouteMode::Unrouted {
            other_method: false
        }
    );
    assert_eq!(
        t.classify(&Method::GET, "/api/v1/setup/reboot"),
        RouteMode::Unrouted { other_method: true }
    );
    assert_eq!(
        t.classify(&Method::GET, "/hls/main/index.m3u8"),
        RouteMode::Hls
    );
    assert_eq!(t.classify(&Method::GET, "/"), RouteMode::OperatorUi);
    assert_eq!(t.classify(&Method::GET, "/cockpit/"), RouteMode::OperatorUi);
    assert_eq!(
        t.classify(&Method::GET, "/setup/network"),
        RouteMode::OperatorUi
    );
    assert_eq!(
        t.classify(&Method::GET, "/api/flights"),
        RouteMode::Unrouted {
            other_method: false
        }
    );
    assert_eq!(
        t.classify(&Method::POST, "/api/status"),
        RouteMode::Unrouted { other_method: true }
    );
}

/// WebRTC playback is served by the front itself: the offer, the teardown and
/// the ICE restart are native.
#[test]
fn whep_is_native() {
    let t = table();
    assert_eq!(t.classify(&Method::POST, "/whep"), RouteMode::Native);
    assert_eq!(
        t.classify(&Method::DELETE, "/whep/abc-123"),
        RouteMode::Native
    );
    assert_eq!(
        t.classify(&Method::PATCH, "/whep/abc-123"),
        RouteMode::Native
    );
    // An unserved method under /whep is a 405, never the dashboard.
    assert_eq!(
        t.classify(&Method::GET, "/whep"),
        RouteMode::Unrouted { other_method: true }
    );
}

#[test]
fn a_wildcard_tail_needs_a_non_empty_tail() {
    let t = table();
    let base = "/api/v1/ground-station/relay-proxy/0a1b2c3d4e5f";
    assert!(t.is_native(&Method::GET, &format!("{base}/healthz")));
    assert!(t.is_native(&Method::GET, &format!("{base}/api/status/full")));
    assert!(!t.is_native(&Method::GET, base));
    assert!(!t.is_native(&Method::GET, &format!("{base}/")));
}

#[test]
fn the_relay_proxy_lane_is_native_under_every_method_it_serves() {
    let t = table();
    let p = "/api/v1/ground-station/relay-proxy/0a1b2c3d4e5f/api/services";
    for m in [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::PATCH,
    ] {
        assert!(t.is_native(&m, p), "{m} {p} must be native");
    }
    assert!(!t.is_native(&Method::OPTIONS, p));
}

/// The plugin lifecycle is native, and the passthrough to a plugin's own API is
/// native under each method it forwards.
#[test]
fn the_plugin_lifecycle_is_native() {
    let t = table();
    for (m, p) in [
        (Method::GET, "/api/plugins"),
        (Method::GET, "/api/v1/plugins/catalog"),
        (Method::POST, "/api/plugins/install"),
        (Method::GET, "/api/plugins/com.example.web"),
        (Method::DELETE, "/api/plugins/com.example.web"),
        (
            Method::GET,
            "/api/plugins/com.example.web/gcs/assets/app.js",
        ),
        (
            Method::DELETE,
            "/api/plugins/com.example.web/perms/event.publish",
        ),
        (Method::GET, "/api/plugins/jobs/3f2a9c1e"),
    ] {
        assert!(t.is_native(&m, p), "{m} {p} must be native");
    }
    let passthrough = "/api/plugins/com.example.web/x/api/live";
    for m in [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
    ] {
        assert!(t.is_native(&m, passthrough), "{m} {passthrough}");
    }
    assert!(!t.is_native(&Method::GET, "/api/plugins/com.example.web/x"));
}
