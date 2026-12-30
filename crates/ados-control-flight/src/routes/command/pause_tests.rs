//! `POST /api/command pauseMission` and `resumeMission` against a fake flight
//! controller that answers each command, on every firmware.

use std::sync::{Arc, Mutex};

use super::*;
use tokio::net::UnixListener;

/// A command as the flight controller got it: opcode and `param1..=param3`.
type Sent = (u32, [f32; 3]);

const PAUSE: u32 = MavCmd::MAV_CMD_DO_PAUSE_CONTINUE as u32;
const SET_MODE: u32 = MavCmd::MAV_CMD_DO_SET_MODE as u32;
const PAUSE_INSIDE: Sent = (PAUSE, [0.0, 0.0, 0.0]);
const CONTINUE_INSIDE: Sent = (PAUSE, [1.0, 0.0, 0.0]);

fn ardupilot_mode(n: f32) -> Sent {
    (SET_MODE, [1.0, n, 0.0])
}

/// Answers every command: accepted, or `refusal` for the opcodes in `refuses`.
fn answering_fc(
    listener: UnixListener,
    refuses: &'static [u32],
    refusal: MavResult,
) -> Arc<Mutex<Vec<Sent>>> {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    tokio::spawn(async move {
        while let Ok((stream, _addr)) = listener.accept().await {
            let (mut rd, mut wr) = stream.into_split();
            let mut hdr = [0u8; 4];
            if rd.read_exact(&mut hdr).await.is_err() {
                continue;
            }
            let mut body = vec![0u8; u32::from_be_bytes(hdr) as usize];
            rd.read_exact(&mut body).await.unwrap();
            let (_h, MavMessage::COMMAND_LONG(c)) = mavlink::parse_v2(&body).unwrap() else {
                panic!("expected COMMAND_LONG on the socket");
            };
            let opcode = c.command as u32;
            log.lock()
                .unwrap()
                .push((opcode, [c.param1, c.param2, c.param3]));
            let result = if refuses.contains(&opcode) {
                refusal
            } else {
                MavResult::MAV_RESULT_ACCEPTED
            };
            let ack = ack_frame(target().0, c.command, result);
            wr.write_all(&encode_record(1, &ack).unwrap())
                .await
                .unwrap();
            // The client reads the ACK, then drops its connection.
            let _ = rd.read(&mut hdr).await;
        }
    });
    sent
}

/// An armed ArduPilot vehicle in its mission, by firmware and `MAV_TYPE`.
fn flying(firmware: &str, mav_type: i64) -> Value {
    json!({
        "fc_connected": true, "autopilot": 3, "mav_type": mav_type,
        "vehicle_firmware": firmware, "armed": true, "mode": "AUTO",
        "system_status": 4, "mission": {"state": "active"}, "vtol_state": "undefined",
    })
}

fn px4() -> Value {
    json!({
        "fc_connected": true, "autopilot": 12, "mav_type": 2, "armed": true,
        "mode": "AUTO.MISSION", "system_status": 4, "mission": {"state": "active"},
    })
}

fn with(mut snapshot: Value, fields: Value) -> Value {
    for (k, v) in fields.as_object().unwrap() {
        snapshot[k] = v.clone();
    }
    snapshot
}

/// Run `cmd` on a vehicle in `snapshot`; the status, the body and what reached
/// the flight controller.
async fn run(
    cmd: &str,
    snapshot: Value,
    refuses: &'static [u32],
) -> (StatusCode, Value, Vec<Sent>) {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("mavlink.sock");
    let sent = answering_fc(
        UnixListener::bind(&sock).unwrap(),
        refuses,
        MavResult::MAV_RESULT_FAILED,
    );
    let state = state_with_socket(dir.path(), sock).with_run_dir(dir.path().to_path_buf());
    state.state.set_snapshot_for_test(snapshot);
    let req = CommandRequest {
        cmd: cmd.to_string(),
        args: vec![],
    };
    let resp = execute_command(State(state), Json(req)).await;
    let code = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let sent = sent.lock().unwrap().clone();
    (code, serde_json::from_slice(&body).unwrap(), sent)
}

/// Every firmware without a pause inside a mission is stopped by its holding
/// mode, in one command.
#[tokio::test]
async fn pause_holds_a_vehicle_that_cannot_pause_inside_its_mission() {
    let hovering = |state: &str| with(flying("plane", 21), json!({"vtol_state": state}));
    for (snapshot, mode, frame) in [
        (flying("plane", 1), "LOITER", ardupilot_mode(12.0)),
        (hovering("fw"), "LOITER", ardupilot_mode(12.0)),
        (hovering("transition_to_fw"), "LOITER", ardupilot_mode(12.0)),
        (hovering("mc"), "QLOITER", ardupilot_mode(19.0)),
        (
            hovering("transition_to_mc"),
            "QLOITER",
            ardupilot_mode(19.0),
        ),
        // A QuadPlane that reports a quadrotor type is still a plane.
        (flying("plane", 2), "LOITER", ardupilot_mode(12.0)),
        (flying("rover", 10), "HOLD", ardupilot_mode(4.0)),
        (flying("sub", 12), "POSHOLD", ardupilot_mode(16.0)),
        (px4(), "LOITER", (SET_MODE, [1.0, 4.0, 3.0])),
    ] {
        let (code, body, sent) = run("pauseMission", snapshot.clone(), &[]).await;
        assert_eq!(code, StatusCode::OK, "{snapshot}: {body}");
        assert_eq!(body["status"], "ok", "{snapshot}: {body}");
        assert_eq!(body["cmd"], "pauseMission", "{snapshot}");
        assert_eq!(body["mode"], mode, "{snapshot}");
        assert_eq!(sent, [frame], "{snapshot}");
    }
}

#[tokio::test]
async fn a_copter_pauses_inside_its_mission_and_brakes_when_it_refuses() {
    let (_, body, sent) = run("pauseMission", flying("copter", 2), &[]).await;
    assert_eq!(body["status"], "ok", "{body}");
    assert!(body.get("mode").is_none(), "{body}");
    assert_eq!(sent, [PAUSE_INSIDE]);

    let (_, body, sent) = run("pauseMission", flying("copter", 2), &[PAUSE]).await;
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["mode"], "BRAKE", "{body}");
    assert_eq!(sent, [PAUSE_INSIDE, ardupilot_mode(17.0)]);
}

/// A refused BRAKE is the answer: no other mode, one that can descend, stands
/// in for it.
#[tokio::test]
async fn a_refused_holding_mode_is_reported() {
    let (code, body, sent) = run("pauseMission", flying("copter", 2), &[PAUSE, SET_MODE]).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], "error", "{body}");
    assert_eq!(body["ack"]["accepted"], json!(false), "{body}");
    assert_eq!(sent, [PAUSE_INSIDE, ardupilot_mode(17.0)]);
}

/// A disarmed vehicle keeps its mode, and one whose firmware is not known yet
/// gets no guessed mode number (a quadrotor type may be a QuadPlane).
#[tokio::test]
async fn pause_changes_no_mode_when_disarmed_or_unidentified() {
    for snapshot in [
        with(flying("plane", 1), json!({"armed": false})),
        with(flying("copter", 2), json!({"armed": false})),
        with(flying("copter", 2), json!({"vehicle_firmware": null})),
    ] {
        let (_, body, sent) = run("pauseMission", snapshot.clone(), &[PAUSE]).await;
        assert_eq!(body["status"], "error", "{snapshot}: {body}");
        assert_eq!(sent, [PAUSE_INSIDE], "{snapshot}");
    }
}

/// Only an answer from the vehicle is a refusal: after silence it may still
/// have taken the pause, and an unfinished one is under way.
#[test]
fn silence_and_progress_are_no_refusals() {
    let answer = |outcome: AckOutcome| {
        let mut body = CommandAnswer::ok("pauseMission");
        merge_ack(&mut body, &outcome);
        body
    };
    let acked = |result| {
        answer(AckOutcome::Acked {
            result,
            statustext: None,
        })
    };
    assert!(pause::refused(&acked(
        MavResult::MAV_RESULT_UNSUPPORTED as u8
    )));
    assert!(!pause::refused(&acked(MAV_RESULT_ACCEPTED)));
    assert!(!pause::refused(&acked(MAV_RESULT_IN_PROGRESS)));
    assert!(!pause::refused(&answer(AckOutcome::NoAck)));
}

#[tokio::test]
async fn neither_interrupts_a_failsafe() {
    for cmd in ["pauseMission", "resumeMission"] {
        for status in [5, 6] {
            let snapshot = with(
                flying("plane", 1),
                json!({"system_status": status, "mode": "RTL"}),
            );
            let (code, body, sent) = run(cmd, snapshot, &[]).await;
            assert_eq!(code, StatusCode::CONFLICT, "{cmd}: {body}");
            assert_eq!(body["code"], "failsafe", "{cmd}: {body}");
            assert!(sent.is_empty(), "{cmd}: {sent:?}");
        }
    }
}

#[tokio::test]
async fn resume_goes_back_into_the_mission_the_vehicle_left() {
    let held =
        |v: Value, mode: &str| with(v, json!({"mode": mode, "mission": {"state": "paused"}}));
    for (snapshot, frame) in [
        (held(flying("plane", 1), "LOITER"), ardupilot_mode(10.0)),
        (held(flying("plane", 21), "QLOITER"), ardupilot_mode(10.0)),
        (held(flying("rover", 10), "HOLD"), ardupilot_mode(10.0)),
        (held(flying("sub", 12), "POSHOLD"), ardupilot_mode(3.0)),
        (held(flying("copter", 2), "BRAKE"), ardupilot_mode(3.0)),
        (held(px4(), "AUTO.LOITER"), (SET_MODE, [1.0, 4.0, 4.0])),
        // Paused inside AUTO: the mode change would be accepted and do nothing.
        (held(flying("copter", 2), "AUTO"), CONTINUE_INSIDE),
    ] {
        let (_, body, sent) = run("resumeMission", snapshot.clone(), &[]).await;
        assert_eq!(body["status"], "ok", "{snapshot}: {body}");
        assert_eq!(sent, [frame], "{snapshot}");
    }
}

/// With nothing paused, a resume must not start a mission.
#[tokio::test]
async fn resume_starts_no_mission() {
    for v in [flying("plane", 1), flying("rover", 10), px4()] {
        let v = with(v, json!({"mode": "LOITER", "mission": {"state": "loaded"}}));
        let (code, body, sent) = run("resumeMission", v.clone(), &[]).await;
        assert_eq!(code, StatusCode::CONFLICT, "{v}: {body}");
        assert_eq!(body["code"], "no_paused_mission", "{v}: {body}");
        assert!(sent.is_empty(), "{v}: {sent:?}");
    }
}
