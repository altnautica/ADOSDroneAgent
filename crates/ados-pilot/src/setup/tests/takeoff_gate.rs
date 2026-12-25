//! Every take-off of the air wizard waits for the same conditions: the first,
//! one of a wizard resumed another day, a lone step's and a tune's second.

use serde_json::{json, Map};

use super::{action_ids, air_ready, Sim, A};
use crate::setup::schema::{StepState, WizardState};
use crate::setup::Engine;

fn press(s: &mut Sim, step: &str, action: &str) -> serde_json::Value {
    s.e.action(A, step, action, &Map::new(), s.now)["err"].clone()
}

#[test]
fn a_lone_flight_step_asks_for_the_open_area_first() {
    let mut s = air_ready();
    s.e.state.data.area = None;
    assert_eq!(s.e.run_step(A, "first_hover", s.now)["ok"], json!(true));
    s.wait_step("preflight", StepState::WaitingUser);
    s.act(A, "preflight", "confirm_area", json!({}));
    s.wait_step("first_hover", StepState::WaitingUser);
    s.run(100);
    s.act(A, "first_hover", "start", json!({}));
    s.until(|s| s.fc.armed, 5_000);
    s.until(|s| s.e.current_view().is_none(), 120_000);
    assert_eq!(
        s.e.wizard_state(A),
        WizardState::NotStarted,
        "still a lone step"
    );
}

#[test]
fn a_resumed_air_wizard_passes_the_preflight_again() {
    let mut s = air_ready();
    assert_eq!(s.e.start(A, s.now)["ok"], json!(true));
    s.act(A, "preflight", "confirm_area", json!({}));
    s.wait_step("first_hover", StepState::WaitingUser);
    s.run(100);
    s.act(A, "first_hover", "start", json!({}));
    s.until(
        |s| s.step_state(A, "first_hover") == StepState::Done,
        120_000,
    );
    s.run(100);
    let at = s.step_id();
    assert_ne!(at.as_deref(), Some("first_hover"));

    let Sim { fc, now, _dir, .. } = s;
    let mut s = Sim {
        e: Engine::new(_dir.path(), 1_794_268_800_000),
        fc,
        now,
        _dir,
    };
    s.until(|s| s.e.uid.is_some() && s.e.params.complete(), 20_000);
    s.run(1_100);
    assert_eq!(s.e.wizard_state(A), WizardState::Interrupted);
    assert_eq!(s.e.resume(A, s.now)["ok"], json!(true));
    assert_eq!(s.step_id().as_deref(), Some("preflight"));
    s.act(A, "preflight", "confirm_area", json!({}));
    // On to the step it was interrupted at, not the hover again.
    assert_eq!(s.step_id(), at);
}

#[test]
fn no_motor_starts_while_a_condition_fails() {
    let mut s = air_ready();
    assert_eq!(s.e.run_step(A, "first_hover", s.now)["ok"], json!(true));
    s.run(100);

    s.fc.inputs.readiness_blockers = vec!["GPS: no fix".into()];
    s.run(100);
    assert_eq!(press(&mut s, "first_hover", "start"), json!("readiness"));
    s.fc.inputs.readiness_blockers.clear();

    s.fc.battery_pct = 40;
    s.run(1_100);
    assert_eq!(press(&mut s, "first_hover", "start"), json!("battery_low"));

    // The FC stops reporting its battery: after 5 s nobody knows it.
    s.fc.battery_pct = -1;
    s.run(6_000);
    assert_eq!(
        press(&mut s, "first_hover", "start"),
        json!("battery_unknown")
    );
    s.fc.battery_pct = 95;
    s.run(1_100);

    // Carried to another field since the operator looked around.
    let area = s.e.state.data.area.as_mut().unwrap();
    area.at = Some((470_000_000, 80_000_000));
    assert_eq!(press(&mut s, "first_hover", "start"), json!("open_area"));
    assert!(!s.fc.armed);
}

#[test]
fn a_condition_lost_between_the_press_and_the_arm_stops_the_take_off() {
    let mut s = air_ready();
    assert_eq!(s.e.run_step(A, "first_hover", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "first_hover", "start", json!({}));
    s.fc.inputs.readiness_blockers = vec!["GPS: no fix".into()];
    s.until(|s| s.state() == Some(StepState::Failed), 5_000);
    assert_eq!(
        s.e.current_view().unwrap().blockers,
        ["setup.blocker.readiness"]
    );
    assert!(!s.fc.armed);
}

#[test]
fn a_tunes_second_take_off_waits_for_the_same_conditions() {
    let mut s = air_ready();
    assert_eq!(s.e.run_step(A, "autotune", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "autotune", "start", json!({}));
    s.until(|s| action_ids(s).contains(&"resume_yaw".into()), 90_000);
    s.run(5_000);
    assert!(!s.fc.armed, "nothing arms on its own");
    s.fc.inputs.readiness_blockers = vec!["GPS: no fix".into()];
    s.run(100);
    assert_eq!(press(&mut s, "autotune", "resume_yaw"), json!("readiness"));
    s.fc.inputs.readiness_blockers.clear();
    s.run(100);
    s.act(A, "autotune", "resume_yaw", json!({}));
    s.until(|s| s.fc.armed, 5_000);
}
