//! `POST /api/command` through the pilot: in `ados` control mode the flight
//! primitives become pilot actions, so they go through the pilot's readiness
//! checks and owner rules instead of reaching the flight controller behind
//! its back. A take-off is the pilot's `launch` in every control mode while
//! the pilot is live, so every take-off lifts off under the pilot (level on an
//! ArduPilot multirotor) and climbs to the height asked for.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};

use crate::routes::command::{CommandAnswer, CommandStatus};

use ados_control_core::state::AppState;

/// The pilot's state older than this does not decide the routing.
const STATE_FRESH_MS: u64 = 2000;
/// How long to wait for the pilot's `action_result`.
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);

/// The pilot action a `/api/command` name maps to, if any.
pub fn action_for(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "arm" => "arm",
        "disarm" => "disarm",
        "takeoff" => "launch",
        "land" => "land",
        "rtl" => "rth",
        "pausemission" => "pause",
        "resumemission" => "resume",
        "killswitch" => "kill",
        // A pilot-only action: with no pilot in control the raw command
        // path has no such command and answers 400.
        "missionskip" => "mission_skip",
        // The place class, set from the terminal UI or a planner.
        "placeclass_open" => "place_class:open",
        "placeclass_confined" => "place_class:confined",
        // "I rebalanced it": the pilot forgets the airframe it learned.
        "airframereset" => "airframe_reset",
        // The operator hands the vehicle back to the swarm.
        "swarmresume" => "swarm_resume",
        _ => return None,
    })
}

/// What a fresh `pilot` kind says about who carries a command.
struct LivePilot {
    control_mode: String,
    /// The pilot's `firmware` readiness item: it flies this flight controller.
    firmware_ok: bool,
}

/// The nav hub's `pilot` kind, when fresh.
fn live_state(state: &AppState) -> Option<Value> {
    let mut status = state.nav.status_body_for(None);
    let pilot = status.get_mut("pilot")?;
    let age = pilot.get("age_ms").and_then(Value::as_u64)?;
    if age > STATE_FRESH_MS {
        return None;
    }
    Some(pilot.get_mut("data")?.take())
}

fn live_pilot(state: &AppState) -> Option<LivePilot> {
    LivePilot::from_data(&live_state(state)?)
}

/// Whether somebody works with this drone through its pilot: holds its sticks or
/// runs a step of the flight controller's setup.
pub fn in_use(state: &AppState) -> bool {
    live_state(state).is_some_and(|pilot| {
        let set = |key: &str| pilot.get(key).is_some_and(|v| !v.is_null());
        set("input_session") || set("setup_step")
    })
}

impl LivePilot {
    fn from_data(data: &Value) -> Option<Self> {
        let firmware_ok = data
            .get("readiness")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|i| {
                    i.get("id").and_then(Value::as_str) == Some("firmware")
                        && i.get("ok").and_then(Value::as_bool) == Some(true)
                })
            });
        Some(Self {
            control_mode: data.get("control_mode")?.as_str()?.to_owned(),
            firmware_ok,
        })
    }
}

/// Whether `action` goes to the pilot (`None`: no fresh pilot state). The
/// flight primitives go only while the pilot owns motion (`ados`). A take-off
/// (`launch`) goes in every control mode, whoever flies after it, but only on
/// a firmware the pilot flies: on any other the flight controller's own
/// take-off stays reachable. The place class, the airframe reset and the swarm
/// resume are the pilot's own, so they go to it in every control mode.
fn routes_to_pilot(action: &str, pilot: Option<&LivePilot>) -> bool {
    let Some(pilot) = pilot else {
        return false;
    };
    match action {
        "launch" => pilot.firmware_ok,
        "airframe_reset" | "swarm_resume" => true,
        _ => pilot.control_mode == "ados" || action.starts_with("place_class:"),
    }
}

/// The pilot's `launch` args for a take-off: hold at `alt_m` once there, or
/// at the pilot's own launch height for the vehicle when none was asked for.
pub fn launch_args(alt_m: Option<f64>) -> Value {
    match alt_m {
        Some(alt) => json!({"after": "hold", "alt_m": alt}),
        None => json!({"after": "hold"}),
    }
}

/// Route `cmd` (with the pilot action's `args`) through the pilot when the
/// pilot owns motion, or for a take-off or a pilot ground setting; `None`
/// keeps the raw COMMAND_LONG path.
pub async fn via_pilot(
    state: &AppState,
    cmd: &str,
    args: Option<Value>,
) -> Option<Result<Json<CommandAnswer>, Response>> {
    let action = action_for(cmd)?;
    if !routes_to_pilot(action, live_pilot(state).as_ref()) {
        return None;
    }
    let socket = state.paths.run_dir.join(ados_protocol::paths::PILOT_SOCK);
    Some(match send_action(&socket, action, args).await {
        Ok(res) => {
            let mut body = CommandAnswer {
                action: Some(action),
                via: Some("pilot"),
                ..CommandAnswer::ok(cmd)
            };
            if !res.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                let err = res.get("err").and_then(Value::as_str).unwrap_or("refused");
                body.status = CommandStatus::Error;
                body.message = Some(format!("pilot refused {action}: {err}"));
            }
            Ok(Json(body))
        }
        Err(e) => {
            tracing::warn!(error = %e, cmd, "pilot_command_failed");
            Err(ados_control_core::routes::detail(
                StatusCode::SERVICE_UNAVAILABLE,
                "ADOS pilot not reachable",
            ))
        }
    })
}

async fn send_action(
    socket: &std::path::Path,
    action: &str,
    args: Option<Value>,
) -> std::io::Result<Value> {
    // The pilot takes a repeated id for the same press, so every request has its
    // own. A ground station matches a radio drone's answer by it.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let started = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let id = format!("api-{:x}-{n:x}", started.as_nanos());
    let mut req = json!({"op": "action", "name": action, "src": "api", "id": id});
    if let Some(args) = args {
        req["args"] = args;
    }
    let (_, body) =
        ados_protocol::pilot::json_to_request_body(&req).map_err(std::io::Error::other)?;
    ados_control_core::ipc::pilot_client::request(socket, &body, "action_result", REPLY_TIMEOUT)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pilot(control_mode: &str, firmware_ok: bool) -> LivePilot {
        LivePilot::from_data(&json!({
            "control_mode": control_mode,
            "readiness": [
                {"id": "position", "ok": true},
                {"id": "firmware", "ok": firmware_ok},
            ],
        }))
        .expect("a pilot kind with a control mode")
    }

    #[test]
    fn flight_primitives_map_to_pilot_actions() {
        assert_eq!(action_for("rtl"), Some("rth"));
        assert_eq!(action_for("takeoff"), Some("launch"));
        assert_eq!(action_for("pausemission"), Some("pause"));
        assert_eq!(action_for("killswitch"), Some("kill"));
        assert_eq!(action_for("missionskip"), Some("mission_skip"));
        assert_eq!(action_for("placeclass_open"), Some("place_class:open"));
        assert_eq!(
            action_for("placeclass_confined"),
            Some("place_class:confined")
        );
        assert_eq!(action_for("airframereset"), Some("airframe_reset"));
        assert_eq!(action_for("swarmresume"), Some("swarm_resume"));
        assert_eq!(action_for("mode"), None);
        assert_eq!(action_for("ekfsourceset"), None);
    }

    #[test]
    fn a_take_off_and_the_airframe_reset_reach_the_pilot_in_every_control_mode() {
        for mode in ["ados", "fc", "gcs"] {
            let live = pilot(mode, true);
            assert!(routes_to_pilot("launch", Some(&live)), "{mode}");
            assert!(routes_to_pilot("airframe_reset", Some(&live)), "{mode}");
            assert!(routes_to_pilot("swarm_resume", Some(&live)), "{mode}");
        }
        // No fresh pilot state: the raw path.
        assert!(!routes_to_pilot("launch", None));
        assert_eq!(
            launch_args(Some(5.5)),
            json!({"after": "hold", "alt_m": 5.5})
        );
        assert_eq!(launch_args(None), json!({"after": "hold"}));
    }

    #[test]
    fn a_take_off_on_a_firmware_the_pilot_does_not_fly_stays_on_the_raw_path() {
        for mode in ["ados", "fc_manual"] {
            assert!(!routes_to_pilot("launch", Some(&pilot(mode, false))));
        }
        // No firmware item reported: not proven, so not the pilot's.
        let unsaid = LivePilot::from_data(&json!({"control_mode": "ados"})).expect("pilot");
        assert!(!routes_to_pilot("launch", Some(&unsaid)));
        // The pilot's own settings still reach it, and it words the refusal.
        assert!(routes_to_pilot(
            "swarm_resume",
            Some(&pilot("fc_manual", false))
        ));
    }

    #[test]
    fn the_place_class_reaches_the_pilot_in_every_control_mode() {
        for mode in ["ados", "fc", "gcs"] {
            let live = pilot(mode, true);
            assert!(
                routes_to_pilot("place_class:confined", Some(&live)),
                "{mode}"
            );
            assert!(routes_to_pilot("place_class:open", Some(&live)), "{mode}");
        }
        // A flight primitive only while the pilot owns motion.
        assert!(routes_to_pilot("rth", Some(&pilot("ados", true))));
        assert!(!routes_to_pilot("rth", Some(&pilot("fc", true))));
        // No fresh pilot state: the raw path.
        assert!(!routes_to_pilot("place_class:open", None));
    }
}
