//! Restoring the saved parameters is followed to its end, and leaves an
//! aircraft nobody has set up.

use serde_json::json;

use super::{Sim, A, G};
use crate::setup::schema::{RevertState, StepState, WizardState};

/// A copter set up (as far as its records say) with a snapshot from before.
fn set_up() -> Sim {
    let mut s = Sim::copter();
    s.e.run_step(G, "frame", s.now);
    s.act(
        G,
        "frame",
        "apply",
        json!({"frame_class": 1, "frame_type": 1, "prop_in": 7, "motor_kv": 1800, "cells": 4}),
    );
    s.until(|s| s.e.current_view().is_none(), 10_000);
    let snaps = s.e.view(s.now).report.snapshots;
    assert_eq!(
        snaps.len(),
        1,
        "snapshot taken before the first parameter-changing step"
    );
    s.e.run_step(G, "initial_params", s.now);
    s.act(G, "initial_params", "apply", json!({"chemistry": "lipo"}));
    s.until(|s| s.e.current_view().is_none(), 10_000);
    assert_eq!(s.step_state(G, "initial_params"), StepState::Done);
    assert_eq!(s.param("INS_GYRO_FILTER"), 57.0);
    assert_eq!(s.param("MOT_HOVER_LEARN"), 2.0);
    s.e.state.ground.state = WizardState::Done;
    s.e.state.air.state = WizardState::Done;
    s
}

fn state(s: &Sim) -> RevertState {
    s.e.view(s.now).revert.expect("a restore to show").state
}

fn ended(s: &Sim) -> bool {
    matches!(state(s), RevertState::Done | RevertState::Failed)
}

#[test]
fn a_restore_writes_restarts_checks_and_ends_not_started() {
    let mut s = set_up();
    assert_eq!(s.e.view(s.now).revert, None);
    let reboots = s.fc.reboots;
    let r = s.e.revert(None, s.now);
    assert_eq!(r["ok"], json!(true), "{r}");
    assert!(r["writes"].as_u64().unwrap() >= 10);
    assert_eq!(state(&s), RevertState::Writing);
    // From the first write on, nothing arms and nothing else runs.
    assert_eq!(s.e.wizard_state(G), WizardState::NotStarted);
    assert!(s.e.setup_needed(s.now).is_some());
    assert_eq!(s.e.start(G, s.now)["err"], json!("reverting"));
    assert_eq!(s.e.revert(None, s.now)["ok"], json!(false));

    s.until(ended, 60_000);
    assert_eq!(state(&s), RevertState::Done);
    assert_eq!(s.fc.reboots, reboots + 1);
    assert_eq!(s.param("INS_GYRO_FILTER"), 20.0);
    assert_eq!(s.param("ATC_ACCEL_P_MAX"), 110_000.0);
    assert_eq!(s.param("MOT_THST_EXPO"), 0.65);
    for w in [G, A] {
        assert_eq!(s.e.wizard_state(w), WizardState::NotStarted);
    }
    assert_ne!(s.step_state(G, "initial_params"), StepState::Done);
    assert_eq!(s.e.start(G, s.now)["ok"], json!(true));
}

#[test]
fn a_restore_the_fc_does_not_take_says_so() {
    let mut s = set_up();
    s.fc.script.unacked_params = vec!["INS_GYRO_FILTER".into()];
    s.e.revert(None, s.now);
    s.until(ended, 120_000);
    let r = s.e.view(s.now).revert.unwrap();
    assert_eq!(r.state, RevertState::Failed);
    assert_eq!(r.failed, ["INS_GYRO_FILTER"]);
    assert_eq!(s.e.wizard_state(G), WizardState::NotStarted);

    // The FC does not come back from the restart.
    let mut s = set_up();
    s.fc.script.reboot_returns = false;
    s.e.revert(None, s.now);
    s.until(ended, 200_000);
    assert_eq!(state(&s), RevertState::Failed);
}

#[test]
fn a_restore_waits_for_the_ground_and_a_real_snapshot() {
    let mut s = set_up();
    // A snapshot name cannot leave the aircraft's directory.
    assert_eq!(s.e.revert(Some("../state.json"), s.now)["ok"], json!(false));
    assert_eq!(s.e.wizard_state(G), WizardState::Done, "nothing changed");
    s.fc.armed = true;
    s.run(1_100);
    assert_eq!(s.e.revert(None, s.now)["err"], json!("armed"));
}
