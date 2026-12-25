use super::*;
use serde_json::json;

fn ok(battery: f64) -> PollResult {
    PollResult {
        setup: Ok(json!({
            "version": "0.99.108",
            "profile": "drone",
            "mavlink": {"connected": true},
            "telemetry": {"battery": {"remaining": battery}}
        })),
        fc_status: None,
        status_full: None,
        profile: ProfileRoutes::default(),
    }
}

#[test]
fn a_failed_poll_keeps_the_snapshot_time_and_records_the_error() {
    let t0 = Instant::now();
    let mut view = AgentView::default();
    view.apply(ok(82.0), t0, "12:00:00".into());
    assert_eq!(view.refreshed.as_deref(), Some("12:00:00"));

    let failed = PollResult {
        setup: Err(RestError::Transport("connection refused".into())),
        fc_status: None,
        status_full: None,
        profile: ProfileRoutes::default(),
    };
    view.apply(failed, t0 + Duration::from_secs(2), "12:00:02".into());
    assert_eq!(
        view.refreshed.as_deref(),
        Some("12:00:00"),
        "the refreshed clock only moves when data actually refreshed"
    );
    assert_eq!(view.error.as_deref(), Some(NO_AGENT));
    assert_eq!(view.dash.as_ref().and_then(|d| d.battery), Some(82.0));
    assert!(!view.is_stale(t0 + Duration::from_secs(2), Duration::from_secs(6)));
    assert!(view.is_stale(t0 + Duration::from_secs(7), Duration::from_secs(6)));

    view.apply(ok(80.0), t0 + Duration::from_secs(8), "12:00:08".into());
    assert_eq!(view.error, None);
    assert_eq!(view.refreshed.as_deref(), Some("12:00:08"));
    assert_eq!(view.history.battery, vec![82.0, 80.0]);
}

#[test]
fn an_auth_failure_keeps_its_status_code() {
    let mut view = AgentView::default();
    let failed = PollResult {
        setup: Err(RestError::Status {
            code: 401,
            body: Some(json!({"detail": "missing key"})),
        }),
        fc_status: None,
        status_full: None,
        profile: ProfileRoutes::default(),
    };
    view.apply(failed, Instant::now(), "12:00:00".into());
    assert_eq!(view.error_code, Some(401));
}

#[test]
fn arm_state_and_mode_come_from_the_consolidated_status() {
    // The native setup status carries no telemetry; the router snapshot
    // rides `/api/status/full`.
    let mut view = AgentView::default();
    let result = PollResult {
        setup: Ok(json!({"profile": "drone", "mavlink": {"connected": true}})),
        fc_status: None,
        status_full: Some(json!({
            "services": [],
            "telemetry": {"armed": false, "mode": "STABILIZE", "battery": {"remaining": 100}}
        })),
        profile: ProfileRoutes::default(),
    };
    view.apply(result, Instant::now(), "12:00:00".into());
    let dash = view.dash.unwrap();
    assert_eq!(dash.armed, Some(false));
    assert_eq!(dash.mode.as_deref(), Some("STABILIZE"));
    assert_eq!(dash.battery, Some(100.0));

    // A dead FC link never shows the snapshot's leftovers.
    let mut view = AgentView::default();
    let result = PollResult {
        setup: Ok(json!({"profile": "drone", "mavlink": {"connected": false}})),
        fc_status: None,
        status_full: Some(json!({"telemetry": {"armed": false, "mode": "STABILIZE"}})),
        profile: ProfileRoutes::default(),
    };
    view.apply(result, Instant::now(), "12:00:00".into());
    assert_eq!(view.dash.unwrap().armed, None);
}

#[test]
fn the_native_status_is_merged_into_the_built_dashboard() {
    let mut view = AgentView::default();
    let result = PollResult {
        setup: Ok(json!({"profile": "drone", "mavlink": {"connected": false}})),
        fc_status: Some(json!({"fcVariant": "inav"})),
        status_full: Some(json!({"services": [{"state": "failed"}]})),
        profile: ProfileRoutes::default(),
    };
    view.apply(result, Instant::now(), "12:00:00".into());
    let dash = view.dash.unwrap();
    assert_eq!(dash.fc_variant.as_deref(), Some("inav"));
    assert_eq!((dash.services_running, dash.services_total), (0, 1));
}
