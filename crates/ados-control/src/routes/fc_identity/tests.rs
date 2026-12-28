use super::*;
use serde_json::json;

#[cfg(unix)]
mod restarts;

/// One tick of a drone that joined no fleet.
async fn reconcile_tick(state: &AppState, path: &std::path::Path) -> Value {
    let beside = |name| path.with_file_name(name);
    let mut reconciler = Reconciler {
        sidecar: path.into(),
        membership: beside("fleet-membership.json"),
        restarter: Restarter::new(beside("restart.json")),
        pending: false,
    };
    reconciler.tick(state, Instant::now()).await
}

fn cfg(slot: u64, enabled: bool) -> Value {
    json!({
        "video": { "wfb": { "fleet_slot": slot } },
        "mavlink": { "adopt_slot_system_id": enabled },
    })
}

#[test]
fn writes_are_off_unless_switched_on() {
    // A drone in no fleet keeps the id its owner gave it.
    assert!(!write_enabled(&json!({})));
    assert!(!write_enabled(&json!({"mavlink": {}})));
    assert!(!write_enabled(&cfg(2, false)));
    assert!(write_enabled(&cfg(2, true)));
}

#[test]
fn an_unset_slot_reads_as_absent_not_as_slot_zero() {
    // Zero is what the config ships with, and zero is not issuable.
    assert_eq!(configured_slot(&json!({})), None);
    assert_eq!(configured_slot(&cfg(0, true)), None);
    assert_eq!(configured_slot(&cfg(3, true)), Some(3));
}

#[test]
fn a_change_is_reported_even_when_the_write_is_off() {
    // The reason the decision runs while switched off: an operator can see
    // what it would do before letting it.
    assert_eq!(
        decide_tick(&cfg(2, false), Some(1), false),
        IdentityOutcome::WouldWrite { target: 2 }
    );
}

#[test]
fn a_change_is_performed_once_the_write_is_on() {
    assert_eq!(
        decide_tick(&cfg(2, true), Some(1), false),
        IdentityOutcome::Written { target: 2 }
    );
}

#[test]
fn an_armed_aircraft_is_deferred_even_with_writes_enabled() {
    // The safety rule outranks the operator's switch: the change needs a
    // reboot, and the motors are live.
    assert_eq!(
        decide_tick(&cfg(2, true), Some(1), true),
        IdentityOutcome::DeferredArmed { target: 2 }
    );
}

#[test]
fn an_aircraft_already_correct_is_silent_in_every_configuration() {
    for enabled in [false, true] {
        for armed in [false, true] {
            assert_eq!(
                decide_tick(&cfg(2, enabled), Some(2), armed),
                IdentityOutcome::Settled,
                "enabled={enabled} armed={armed}"
            );
        }
    }
}

#[test]
fn an_unknown_current_identity_decides_nothing() {
    // Writing without knowing the present value would mean rebooting an
    // autopilot to change something that may already be right.
    assert!(matches!(
        decide_tick(&cfg(2, true), None, false),
        IdentityOutcome::Undecided(_)
    ));
}

#[test]
fn an_aircraft_with_no_slot_decides_nothing_even_with_writes_on() {
    assert!(matches!(
        decide_tick(&cfg(0, true), Some(1), false),
        IdentityOutcome::Undecided(_)
    ));
}

#[test]
fn reporting_every_outcome_is_infallible() {
    // The reporter runs on a loop that must not be the thing that dies.
    for o in [
        IdentityOutcome::Settled,
        IdentityOutcome::Written { target: 2 },
        IdentityOutcome::WouldWrite { target: 2 },
        IdentityOutcome::DeferredArmed { target: 2 },
        IdentityOutcome::Undecided("x"),
        IdentityOutcome::NotReady { target: 2 },
        IdentityOutcome::WriteFailed { target: 2 },
    ] {
        report(&o);
    }
}

/// An `AppState` under `dir` whose config carries slot 2 and the write
/// flag `enabled`; the MAVLink socket is absent, so any PARAM_SET attempt
/// would surface as an `error` outcome.
fn state_with_config(dir: &std::path::Path, enabled: bool) -> AppState {
    state_on_slot(dir, 2, enabled)
}

fn state_on_slot(dir: &std::path::Path, slot: u8, enabled: bool) -> AppState {
    use ados_control_core::auth::PairingState;
    use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
    use ados_control_core::state::PairingPaths;
    use std::sync::Arc;
    let config = dir.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "video:\n  wfb:\n    fleet_slot: {slot}\nmavlink:\n  adopt_slot_system_id: {enabled}\n"
        ),
    )
    .unwrap();
    let pairing_paths = PairingPaths {
        config,
        pairing_json: dir.join("pairing.json"),
        wfb_key_dir: dir.join("wfb"),
        bind_state: dir.join("bind-state.json"),
        profile_conf: dir.join("profile.conf"),
        mesh_role: dir.join("mesh-role"),
        relay_secret: dir.join("relay-peer-secret"),
    };
    AppState::new(
        Arc::new(PairingState::with_path(dir.join("pairing.json"))),
        StateIpcClient::disconnected(),
        MavlinkIpcClient::new(dir.join("mavlink.sock")),
        LogdQueryClient::new(dir.join("absent-logd.sock")),
        dir.join("board.json"),
        pairing_paths,
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            dir.join("dashboard-pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            dir.join("mcp-token.json"),
        )),
    )
    .with_params_path(dir.join("params.json"))
}

fn read_sidecar(path: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn reconciler_defers_while_armed_and_writes_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_config(dir.path(), true);
    state.state.set_snapshot_for_test(json!({
        "armed": true,
        "fc_connected": true,
        "fc_system_id": 1,
        "fc_component_id": 1,
    }));
    let path = dir.path().join("fc-identity.json");
    let body = reconcile_tick(&state, &path).await;
    assert_eq!(
        body["outcome"], "deferred_armed",
        "no PARAM_SET while armed"
    );
    let on_disk = read_sidecar(&path);
    assert_eq!(on_disk["version"], SIDECAR_VERSION);
    assert_eq!(on_disk["enabled"], true);
    assert_eq!(on_disk["outcome"], "deferred_armed");
    assert_eq!(on_disk["wanted_system_id"], 2);
    assert_eq!(on_disk["current_system_id"], 1);
    assert!(on_disk["at_ms"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn disabled_flag_reports_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_config(dir.path(), false);
    state.state.set_snapshot_for_test(json!({
        "armed": false,
        "fc_system_id": 1,
        "fc_component_id": 1,
    }));
    let path = dir.path().join("fc-identity.json");
    reconcile_tick(&state, &path).await;
    let on_disk = read_sidecar(&path);
    assert_eq!(on_disk["enabled"], false);
    assert_eq!(on_disk["outcome"], "disabled");
    assert_eq!(on_disk["wanted_system_id"], 2);
}

#[tokio::test]
async fn an_unknown_identity_reports_null_rather_than_a_guess() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_config(dir.path(), false);
    let path = dir.path().join("fc-identity.json");
    reconcile_tick(&state, &path).await;
    let on_disk = read_sidecar(&path);
    assert_eq!(on_disk["current_system_id"], Value::Null);
    assert_eq!(on_disk["wanted_system_id"], Value::Null);
}

#[tokio::test]
async fn cached_system_id_is_read_under_every_firmwares_name() {
    for name in ados_control_core::fc_target::SYSID_PARAMS {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_config(dir.path(), false);
        let cache = json!({ name: { "value": 1 } }).to_string();
        std::fs::write(dir.path().join("params.json"), cache).unwrap();
        let path = dir.path().join("fc-identity.json");
        reconcile_tick(&state, &path).await;
        assert_eq!(read_sidecar(&path)["current_system_id"], 1, "{name}");
    }
}

#[tokio::test]
async fn a_stored_id_waits_for_the_restart_and_is_not_written_again() {
    for name in ados_control_core::fc_target::SYSID_PARAMS {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_config(dir.path(), true);
        let on_the_ground = json!({
            "armed": false, "fc_connected": true, "fc_system_id": 1, "fc_component_id": 1,
        });
        state.state.set_snapshot_for_test(on_the_ground);
        let path = dir.path().join("fc-identity.json");
        let store = |value: u8| {
            let cache = json!({ name: { "value": value, "param_type": 6 } }).to_string();
            std::fs::write(dir.path().join("params.json"), cache).unwrap();
        };
        // No parameter listed yet: nothing is guessed, nothing refused.
        assert_eq!(reconcile_tick(&state, &path).await["outcome"], "waiting");
        // Listed, but the MAVLink socket is down.
        store(1);
        assert_eq!(reconcile_tick(&state, &path).await["outcome"], "waiting");
        // Stored: a write would need the socket.
        store(2);
        let body = reconcile_tick(&state, &path).await;
        assert_eq!(body["outcome"], "written", "{name}");
        // In no fleet it joined, whoever gave it the slot restarts it.
        let note = body["note"].as_str().unwrap();
        assert!(note.contains("off and on"), "{note}");
        assert_eq!(body["current_system_id"], 1);
    }
}
