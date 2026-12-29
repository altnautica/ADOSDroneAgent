//! What a flight or a bench test did not measure is said to be missing: a
//! stream the FC never sent, or a motor test it never answered, is no pass.

use ados_protocol::mavlink::ardupilotmega::{MavAutopilot, MavCmd, MavResult, MavType};
use serde_json::{json, Value};

use super::safety::{plane, start_step};
use super::{air_ready, Sim, A, G};
use crate::setup::schema::StepState;

const NOT_MEASURED: &str = "setup.blocker.not_measured";

fn not_measured(s: &mut Sim, step: &str) -> Value {
    s.until(|s| s.state() == Some(StepState::Failed), 200_000);
    assert_eq!(s.e.current_view().unwrap().blockers, [NOT_MEASURED]);
    s.result(A, step)["not_measured"].clone()
}

#[test]
fn a_hover_without_its_streams_is_not_a_pass() {
    // ATTITUDE at 10 Hz cannot show an oscillation, no VIBRATION no
    // vibration, and without the FC's attitude target there is no error.
    for (muted, missing) in [
        (30, "oscillation"),
        (241, "vibration"),
        (62, "attitude_error"),
    ] {
        let mut s = air_ready();
        s.fc.script.muted = vec![muted];
        start_step(&mut s, "first_hover");
        assert_eq!(not_measured(&mut s, "first_hover"), json!([missing]));
        assert!(!s.fc.armed, "{missing}: landed first");
    }
    let mut s = air_ready();
    s.fc.script.muted = vec![241];
    start_step(&mut s, "first_hover");
    not_measured(&mut s, "first_hover");
    assert_eq!(
        s.result(A, "first_hover")["vibration"],
        json!("not_measured")
    );
}

#[test]
fn a_first_flight_needs_a_tracking_error() {
    let mut s = plane();
    s.fc.script.muted = vec![62];
    start_step(&mut s, "first_flight");
    assert_eq!(
        not_measured(&mut s, "first_flight"),
        json!(["track_err_rms_deg"])
    );
}

#[test]
fn verify_without_a_first_hover_to_compare_with_is_no_verdict() {
    let mut s = air_ready();
    start_step(&mut s, "verify");
    assert_eq!(
        not_measured(&mut s, "verify"),
        json!(["first_attitude_error"])
    );
    // With one it passes.
    let mut s = air_ready();
    s.e.state.data.baseline_att_err_deg = Some([1.0, 1.0]);
    start_step(&mut s, "verify");
    s.until(|s| s.e.current_view().is_none(), 120_000);
    assert_eq!(s.step_state(A, "verify"), StepState::Done);
}

pub(super) fn px4_quad() -> Sim {
    let mut p = std::collections::BTreeMap::new();
    for (k, v) in [
        ("CA_ROTOR_COUNT", 4.0),
        ("CA_ROTOR0_KM", 0.05),
        ("CA_ROTOR1_KM", 0.05),
        ("CA_ROTOR2_KM", -0.05),
        ("CA_ROTOR3_KM", 0.0),
        ("BAT1_CAPACITY", 4000.0),
        ("BAT1_V_DIV", 18.0),
        ("BAT1_N_CELLS", 0.0),
    ] {
        p.insert(k.to_string(), v);
    }
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
    s.fc.autopilot = MavAutopilot::MAV_AUTOPILOT_PX4;
    s.run(1_100);
    s
}

fn question(s: &Sim) -> Option<String> {
    let v = s.e.current_view()?;
    Some(v.live.get("question_key")?.as_str()?.to_string())
}

#[test]
fn px4_motors_go_by_their_number_and_the_mixers_direction() {
    let mut s = px4_quad();
    s.e.run_step(G, "outputs", s.now);
    let mut dirs = Vec::new();
    for _ in 0..4 {
        let dir =
            s.e.current_view()
                .unwrap()
                .live
                .get("expected_dir")
                .cloned();
        s.act(G, "outputs", "test", json!({}));
        s.until(|s| question(s).is_some(), 5_000);
        s.act(G, "outputs", "answer_yes", json!({}));
        if dir.is_some() {
            assert_eq!(
                question(&s).as_deref(),
                Some("setup.question.motor_direction")
            );
            s.act(G, "outputs", "answer_yes", json!({}));
        }
        dirs.push(dir);
    }
    let motors: Vec<f32> = s
        .sent_cmds(MavCmd::MAV_CMD_ACTUATOR_TEST)
        .iter()
        .map(|p| p[4])
        .collect();
    assert_eq!(motors, [1.0, 2.0, 3.0, 4.0]);
    // Positive drag turns counter-clockwise; without one nothing is claimed.
    assert_eq!(
        dirs,
        [
            Some(json!("ccw")),
            Some(json!("ccw")),
            Some(json!("cw")),
            None
        ]
    );
}

#[test]
fn a_motor_test_the_fc_did_not_accept_fails_the_step() {
    for px4 in [false, true] {
        for (ack, blocker) in [
            (
                Some(MavResult::MAV_RESULT_FAILED),
                "setup.blocker.motor_test_refused",
            ),
            (
                Some(MavResult::MAV_RESULT_TEMPORARILY_REJECTED),
                "setup.blocker.motor_test_refused",
            ),
            (None, "setup.blocker.motor_test_no_answer"),
        ] {
            let mut s = if px4 { px4_quad() } else { Sim::copter() };
            s.fc.script.motor_test_ack = ack;
            s.e.run_step(G, "outputs", s.now);
            s.act(G, "outputs", "test", json!({}));
            s.until(|s| s.state() == Some(StepState::Failed), 5_000);
            assert_eq!(s.e.current_view().unwrap().blockers, [blocker]);
            assert_eq!(question(&s), None, "px4 {px4}: nothing to ask about");
        }
    }
}

#[test]
fn px4_gets_the_cell_count_the_operator_gave() {
    // A 4S pack at 3.15 V a cell reads 12.6 V, which looks like a middling
    // 3S: the count is the operator's, not a guess from the voltage.
    let mut s = px4_quad();
    let args = json!({"capacity_mah": 4000.0, "measured_v": 12.6});
    s.e.run_step(G, "battery", s.now);
    assert_eq!(
        s.e.action(G, "battery", "apply", args.as_object().unwrap(), s.now)["err"],
        json!("frame_first")
    );
    s.e.state.data.cells = Some(4.0);
    s.act(G, "battery", "apply", args);
    s.until(|s| s.e.current_view().is_none(), 10_000);
    assert_eq!(s.param("BAT1_N_CELLS"), 4.0);
    let r = s.result(G, "battery");
    assert_eq!(r["cells_detected"], json!(3));
    assert_eq!(r["cells_match"], json!(true));
}
