//! A tune passes only when the FC reported every axis it was asked for, and
//! it lands at a landing's speed.

use serde_json::json;

use super::safety::{plane, start_step};
use super::{action_ids, air_ready, Sim, A};
use crate::setup::schema::StepState;

const FAILED: &str = "setup.blocker.autotune_failed";

fn failed(s: &mut Sim, max_ms: u64) {
    s.until(|s| s.state() == Some(StepState::Failed), max_ms);
    assert_eq!(s.e.current_view().unwrap().blockers, [FAILED]);
}

#[test]
fn a_round_the_fc_did_not_report_saved_fails_the_tune() {
    let mut s = air_ready();
    s.fc.script.saved_text = false;
    start_step(&mut s, "autotune");
    failed(&mut s, 90_000);
    let r = s.result(A, "autotune");
    assert_eq!(r["copter_axes_saved"], json!([]));
    assert!(!s.fc.armed);

    // Roll and pitch saved, yaw not: the yaw round stays open.
    let mut s = air_ready();
    start_step(&mut s, "autotune");
    s.until(|s| action_ids(s).contains(&"resume_yaw".into()), 90_000);
    s.fc.script.saved_text = false;
    s.act(A, "autotune", "resume_yaw", json!({}));
    failed(&mut s, 90_000);
    assert!(s.e.data().autotune_yaw_pending);
}

#[test]
fn a_wing_needs_both_axes_finished() {
    let mut s = plane();
    s.fc.script.wing_axes = vec!["Roll"];
    start_step(&mut s, "autotune");
    failed(&mut s, 400_000);
    assert_eq!(s.result(A, "autotune")["plane_axes_done"], json!(["roll"]));

    let mut s = plane();
    start_step(&mut s, "autotune");
    s.until(|s| s.e.current_view().is_none(), 200_000);
    assert_eq!(s.step_state(A, "autotune"), StepState::Done);
}

#[test]
fn a_tune_lands_at_one_metre_a_second_and_slower_near_the_ground() {
    let mut s = air_ready();
    start_step(&mut s, "autotune");
    s.until(|s| s.fc.alt > 7.5, 60_000);
    s.until(|s| s.fc.alt < 7.0, 60_000);
    let (mut fast, mut slow) = (0.0f32, 0.0f32);
    while s.fc.alt > 0.1 {
        let before = s.fc.alt;
        s.run(100);
        let v = (before - s.fc.alt) / 0.1;
        if s.fc.alt > 2.3 {
            fast = fast.max(v);
        } else if before < 1.7 {
            slow = slow.max(v);
        }
    }
    assert!((fast - 1.0).abs() < 0.05, "{fast} m/s high up");
    assert!((slow - 0.4).abs() < 0.05, "{slow} m/s near the ground");
}
