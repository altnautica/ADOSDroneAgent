//! `pauseMission` and `resumeMission` on a flight controller the pilot does not
//! fly.
//!
//! Only ArduCopter pauses inside a mission (`MAV_CMD_DO_PAUSE_CONTINUE`, 193).
//! ArduPlane, Rover, ArduSub and PX4 answer it UNSUPPORTED and fly on, so a
//! pause puts them in their holding mode instead. A copter that refuses 193 (no
//! mission runs, or its take-off or landing item does) goes to its holding mode
//! too. Resume mirrors it: a copter paused inside its mission continues, and a
//! vehicle that left the mission to hold goes back into it, at the item it was
//! on.
//!
//! Neither interrupts a failsafe: the route answers 409 `code: "failsafe"`
//! before any frame is built.

use super::reposition::in_failsafe;
use super::*;

/// `vtol_state` names of a VTOL that hovers or slows down to it.
const HOVERING: [&str; 2] = ["mc", "transition_to_mc"];
/// The names the state reports for the modes that fly the mission.
const MISSION_MODES: [&str; 3] = ["AUTO", "AUTO_RTL", "AUTO.MISSION"];

fn text<'a>(snapshot: Option<&'a Value>, pointer: &str) -> Option<&'a str> {
    snapshot?.pointer(pointer)?.as_str()
}

/// The mode that stops this vehicle where it is, or `None` while its firmware
/// is not identified. BRAKE holds whatever the sticks say; LOITER is a plane's
/// circle and PX4's Hold. It would send a hovering VTOL off on its wings, low
/// over the ground, so that one gets QLOITER.
pub(super) fn holding_mode(fc: FcIdentity, vtol_state: Option<&str>) -> Option<&'static str> {
    if fc.autopilot == MAV_AUTOPILOT_PX4 {
        return Some("LOITER");
    }
    Some(
        match ArduPilotFirmware::resolve(fc.firmware, fc.mav_type)? {
            ArduPilotFirmware::Copter => "BRAKE",
            ArduPilotFirmware::Plane if vtol_state.is_some_and(|s| HOVERING.contains(&s)) => {
                "QLOITER"
            }
            ArduPilotFirmware::Plane => "LOITER",
            ArduPilotFirmware::Rover => "HOLD",
            ArduPilotFirmware::Sub => "POSHOLD",
        },
    )
}

/// Whether the vehicle itself answered that it will not do it. A command nobody
/// answered is not a refusal: the vehicle may still have taken it.
pub(super) fn refused(answer: &CommandAnswer) -> bool {
    answer
        .ack
        .as_ref()
        .is_some_and(|a| a.accepted == Some(false) && a.result != Some(MAV_RESULT_IN_PROGRESS))
}

/// Run `cmd` (`pausemission` or `resumemission`) on the flight controller
/// `target`.
#[allow(clippy::result_large_err)]
pub(super) async fn pause_or_resume(
    state: &AppState,
    cmd: &str,
    target: (u8, u8),
) -> Result<Json<CommandAnswer>, Response> {
    if in_failsafe(state) {
        return Err(conflict(
            "the flight controller is in a failsafe",
            "failsafe",
        ));
    }
    let fc = state.fc_identity();
    let snapshot = state.state.snapshot();
    let snapshot = snapshot.as_ref();
    let copter = fc.autopilot != MAV_AUTOPILOT_PX4
        && ArduPilotFirmware::resolve(fc.firmware, fc.mav_type) == Some(ArduPilotFirmware::Copter);
    // 193: the pause or the continue inside a mission.
    let (inside, body) = build_command(cmd, &[], fc).map_err(IntoResponse::into_response)?;
    let in_mission = || send(state, cmd, target, inside.clone(), body.clone());
    let enter = |mode: &'static str| {
        let body = CommandAnswer {
            mode: Some(mode.to_string()),
            ..body.clone()
        };
        async move {
            let params = set_mode_params_for_name(mode, fc).map_err(IntoResponse::into_response)?;
            let frame = command_long(MavCmd::MAV_CMD_DO_SET_MODE, params);
            send(state, cmd, target, frame, body).await
        }
    };

    if cmd == "resumemission" {
        let paused = text(snapshot, "/mission/state") == Some("paused");
        let inside = text(snapshot, "/mode").is_some_and(|m| MISSION_MODES.contains(&m));
        return match holding_mode(fc, None) {
            Some(_) if paused && !(copter && inside) => enter("AUTO").await,
            Some(_) if !copter => Err(conflict("there is no paused mission", "no_paused_mission")),
            _ => in_mission().await,
        };
    }

    // A disarmed vehicle keeps its mode, and an unidentified one has no mode
    // number to command: both answer 193 for themselves.
    let armed = snapshot
        .and_then(|s| s.get("armed"))
        .and_then(Value::as_bool)
        == Some(true);
    let mode = holding_mode(fc, text(snapshot, "/vtol_state"));
    let Some(mode) = mode.filter(|_| armed) else {
        return in_mission().await;
    };
    if copter {
        let answer = in_mission().await?;
        if !refused(&answer) {
            return Ok(answer);
        }
    }
    enter(mode).await
}

#[allow(clippy::result_large_err)]
async fn send(
    state: &AppState,
    cmd: &str,
    target: (u8, u8),
    frame: COMMAND_LONG_DATA,
    body: CommandAnswer,
) -> Result<Json<CommandAnswer>, Response> {
    send_and_report(state, cmd, &addressed(frame, target), body).await
}
