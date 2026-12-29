//! The outputs step's motor-direction fix: the reversal in software counts
//! only once the motor was seen turning the right way after the reboot.

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavType};
use serde_json::json;

use super::{ap_copter_params, Sim, G};
use crate::setup::schema::StepState;

/// A quad X on DShot600 with the motor on output 4 (motor B of the test
/// order) wired the wrong way, at the outputs step.
fn quad(esc_type: f32) -> Sim {
    let mut p = ap_copter_params();
    p.insert("MOT_PWM_TYPE".into(), 6.0);
    p.insert("SERVO_DSHOT_ESC".into(), esc_type);
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
    s.fc.wired_wrong = 1 << 3;
    s.e.run_step(G, "outputs", s.now);
    s
}

fn question(s: &Sim) -> Option<String> {
    let v = s.e.current_view()?;
    Some(v.live.get("question_key")?.as_str()?.to_string())
}

/// Spins the motor on show and answers what the fake FC's motor does.
fn spin_and_answer(s: &mut Sim) {
    let v = s.e.current_view().unwrap();
    let motor = v.live["motor_number"].as_u64().unwrap() as u8;
    s.act(G, "outputs", "test", json!({}));
    s.until(
        |s| question(s).as_deref() == Some("setup.question.motor_position"),
        5_000,
    );
    s.act(G, "outputs", "answer_yes", json!({}));
    let answer = if s.fc.turns_wrong(motor) {
        "answer_no"
    } else {
        "answer_yes"
    };
    s.act(G, "outputs", answer, json!({}));
}

/// The step asks for the changed motor again after the reboot.
fn wait_recheck(s: &mut Sim) {
    s.until(
        |s| {
            s.fc.reboots == 1
                && s.e.current_view().is_some_and(|v| {
                    v.state == StepState::WaitingUser && v.body_key == "setup.outputs.body.recheck"
                })
        },
        20_000,
    );
    assert_eq!(s.e.current_view().unwrap().live["motor_number"], json!(4));
}

#[test]
fn a_reversed_motor_is_done_only_after_it_was_seen_turning_right() {
    let mut s = quad(1.0);
    for _ in 0..4 {
        spin_and_answer(&mut s);
    }
    wait_recheck(&mut s);
    assert_eq!(s.param("SERVO_BLH_RVMASK"), 8.0);
    assert_eq!(s.param("SERVO_BLH_AUTO"), 1.0);
    assert!(!s.fc.turns_wrong(4));
    spin_and_answer(&mut s);
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(s.step_state(G, "outputs"), StepState::Done);
    let r = s.result(G, "outputs");
    assert_eq!(r["reversed_dshot"], json!([4]));
    assert_eq!(r["tested"], json!(4));
    assert_eq!(s.sent_cmds(MavCmd::MAV_CMD_DO_MOTOR_TEST).len(), 5);
    assert_eq!(s.fc.reboots, 1);
}

#[test]
fn an_unset_esc_type_is_asked_for_and_written_before_the_reversal() {
    let mut s = quad(0.0);
    s.fc.wired_wrong |= 1 << 2;
    spin_and_answer(&mut s);
    spin_and_answer(&mut s);
    assert_eq!(question(&s).as_deref(), Some("setup.question.dshot_esc"));
    assert_eq!(s.param("SERVO_BLH_RVMASK"), 0.0, "nothing reversed yet");
    s.act(G, "outputs", "esc_blheli_s", json!({}));
    // The second wrong motor does not ask again.
    spin_and_answer(&mut s);
    spin_and_answer(&mut s);
    wait_recheck(&mut s);
    assert_eq!(s.param("SERVO_DSHOT_ESC"), 2.0);
    spin_and_answer(&mut s);
    spin_and_answer(&mut s);
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(s.step_state(G, "outputs"), StepState::Done);
    assert!(!s.fc.turns_wrong(4) && !s.fc.turns_wrong(3));
}

#[test]
fn an_unknown_esc_gets_its_wires_swapped() {
    let mut s = quad(0.0);
    spin_and_answer(&mut s);
    spin_and_answer(&mut s);
    s.act(G, "outputs", "esc_other", json!({}));
    spin_and_answer(&mut s);
    spin_and_answer(&mut s);
    swap_wires_asked(&mut s);
    assert_eq!(s.param("SERVO_BLH_RVMASK"), 0.0);
    assert_eq!(s.param("SERVO_DSHOT_ESC"), 0.0);
    assert_eq!(s.fc.reboots, 0);
}

#[test]
fn a_reversal_the_esc_ignores_ends_in_swapped_wires_never_in_done() {
    let mut s = quad(1.0);
    for _ in 0..4 {
        spin_and_answer(&mut s);
    }
    wait_recheck(&mut s);
    // This ESC does not take the reverse command.
    s.fc.wired_wrong ^= 1 << 3;
    assert!(s.fc.turns_wrong(4));
    spin_and_answer(&mut s);
    swap_wires_asked(&mut s);
    assert_eq!(
        s.param("SERVO_BLH_RVMASK"),
        0.0,
        "swapped wires are not reversed as well"
    );
    assert_eq!(s.result(G, "outputs")["reversed_dshot"], json!([]));
}

#[test]
fn a_motor_without_dshot_gets_its_wires_swapped() {
    // PWM, and PWMRange (8), which is above the DShot range.
    for pwm in [0.0, 8.0] {
        let mut p = ap_copter_params();
        p.insert("MOT_PWM_TYPE".into(), pwm);
        let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
        s.fc.wired_wrong = 1 << 3;
        s.e.run_step(G, "outputs", s.now);
        for _ in 0..4 {
            spin_and_answer(&mut s);
        }
        swap_wires_asked(&mut s);
        assert_eq!(s.param("SERVO_BLH_RVMASK"), 0.0);
    }
}

fn swap_wires_asked(s: &mut Sim) {
    s.until(|s| s.state() == Some(StepState::Failed), 5_000);
    let v = s.e.current_view().unwrap();
    assert_eq!(v.blockers, ["setup.blocker.swap_motor_wires"]);
    assert_eq!(s.result(G, "outputs")["swap_wires"], json!([4]));
}
