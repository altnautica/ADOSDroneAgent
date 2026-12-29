//! `POST /api/wfb/move`: go to another radio channel of the ground station.
//!
//! A ground station with several radio groups runs one channel per group and
//! asks a drone to change group. The radio service does it
//! ([`ados_radio`'s channel move](ados_protocol::commands::RadioCommand::Move)):
//! it answers first, then leaves, and is back within seconds unless it hears the
//! ground station on the new channel. So `moving` says the drone is on its way.
//!
//! Refused:
//!
//! * for a drone that flies in a swarm: the drones of a swarm hear each other
//!   only on one channel;
//! * unless the aircraft is known to be disarmed, or has no flight controller.
//!   When the ground station balances its channels (`automatic`), steady flight
//!   will do, but never a takeoff, a landing or a flight home;
//! * while a hop, a bind or another move has the radio.
//!
//! Every refusal is `{"error": "<code>", "detail": "<why>"}`.
//!
//! The radio leaves the channel it settled on in a run-dir file, and
//! [`run_radio_home_keeper`] saves it to the configuration as
//! `video.wfb.fleet_channel`, beside the operator's own `channel`. The radio is
//! on that channel already and does not restart for it. The file is removed once
//! saved, so it never undoes a radio bind, which clears the key.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ados_config::store::{section_path, update_config};
use ados_control_core::ipc::cmd::{self, CmdFailure};
use ados_control_core::state::AppState;
use ados_control_gs::routes::gs_fleet_bearer::phase::Phase;
use ados_protocol::commands::RadioCommand;
use ados_protocol::radio_groups::RadioHome;
use ados_protocol::sidecar::{read_fresh_from, Reading};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The radio answers a move before it leaves.
const RADIO_CMD_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a channel to save is looked for.
const KEEP_EVERY: Duration = Duration::from_secs(2);

/// The `POST /api/wfb/move` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RadioMoveRequest {
    /// The radio group the ground station moves this drone to.
    pub group: String,
    /// That group's channel.
    pub channel: u8,
    /// The ground station balances its channels: steady flight is no obstacle.
    #[serde(default)]
    pub automatic: bool,
}

/// `POST /api/wfb/move`: the drone is on its way.
#[derive(Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct RadioMoving {
    /// Always `true`.
    pub moving: bool,
}

/// What decides whether this drone may go.
struct Situation {
    in_swarm: bool,
    disarmed: bool,
    phase: Option<Phase>,
}

fn refuse(status: StatusCode, error: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": error, "detail": detail.into() })),
    )
        .into_response()
}

/// `POST /api/wfb/move`.
#[allow(clippy::result_large_err)]
pub async fn post_wfb_move(
    State(state): State<AppState>,
    Json(body): Json<RadioMoveRequest>,
) -> Result<Json<RadioMoving>, Response> {
    let snapshot = state.state.snapshot_at();
    let situation = Situation {
        in_swarm: flies_in_a_swarm(&ados_protocol::paths::config_path()),
        phase: snapshot
            .as_ref()
            .filter(|(at, _)| at.elapsed() <= ados_protocol::armed::ARMED_STATE_MAX_AGE)
            .and_then(|(_, vehicle)| Phase::read(vehicle)),
        disarmed: ados_protocol::armed::link_may_drop(snapshot),
    };
    start_move(
        &ados_protocol::paths::run_path("radio-cmd"),
        &situation,
        &body,
    )
    .await
}

/// Whether this drone takes part in a swarm; a configuration that cannot be
/// read counts as one that does.
fn flies_in_a_swarm(config: &Path) -> bool {
    let text = match std::fs::read_to_string(config) {
        Ok(text) => text,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    let Ok(doc) = serde_norway::from_str::<serde_norway::Value>(&text) else {
        return true;
    };
    let enabled = doc.get("swarm").and_then(|s| s.get("enabled"));
    enabled.and_then(serde_norway::Value::as_bool) == Some(true)
}

#[allow(clippy::result_large_err)]
async fn start_move(
    socket: &Path,
    drone: &Situation,
    asked: &RadioMoveRequest,
) -> Result<Json<RadioMoving>, Response> {
    let conflict = |error, detail: &str| Err(refuse(StatusCode::CONFLICT, error, detail));
    if drone.in_swarm {
        return conflict(
            "E_SWARM",
            "The drone flies in a swarm, whose drones hear each other on one channel only.",
        );
    }
    if !drone.disarmed && !(asked.automatic && Phase::may_move(drone.phase)) {
        return conflict(
            "E_ARMED",
            if asked.automatic {
                "The drone is not in steady flight. It stays on its radio channel."
            } else {
                "The drone is armed, or its armed state is not known. It stays on its radio channel."
            },
        );
    }
    let command = RadioCommand::Move {
        channel: Some(asked.channel),
    };
    match cmd::roundtrip(socket, &command, RADIO_CMD_TIMEOUT).await {
        Ok(reply) if reply.get("ok") == Some(&Value::Bool(true)) => {
            tracing::info!(group = %asked.group, channel = asked.channel, "radio_move_accepted");
            Ok(Json(RadioMoving { moving: true }))
        }
        Ok(reply) => {
            let (error, detail) = refusal(
                reply.get("error").and_then(Value::as_str).unwrap_or(""),
                asked.channel,
            );
            conflict(error, &detail)
        }
        Err(CmdFailure::Unreachable) => Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_RADIO_DOWN",
            "The drone's radio is not running.",
        )),
        // It may be going. A 504 says that nobody knows, and the ground station
        // keeps listening for the drone on both channels.
        Err(CmdFailure::Timeout | CmdFailure::BadReply) => Err(refuse(
            StatusCode::GATEWAY_TIMEOUT,
            "E_RADIO_SILENT",
            "The drone's radio did not answer.",
        )),
    }
}

/// The radio's own word for a refusal, for the operator.
fn refusal(word: &str, channel: u8) -> (&'static str, String) {
    match word {
        "invalid channel" => (
            "E_CHANNEL",
            format!("The drone's radio may not use channel {channel} in its region."),
        ),
        "mid-bind" => ("E_BIND_ACTIVE", "The drone is being paired.".into()),
        "not paired" => ("E_NOT_PAIRED", "The drone's radio is not paired.".into()),
        "hopping" | "late" => (
            "E_RADIO_BUSY",
            "The drone's radio is changing channel already.".into(),
        ),
        _ => ("E_RADIO_DOWN", "The drone's radio is not ready.".into()),
    }
}

/// Save the channel the radio settled on, for the life of the front.
pub async fn run_radio_home_keeper(config: PathBuf) {
    let file = ados_protocol::paths::radio_home_json();
    let mut tick = tokio::time::interval(KEEP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let (file, config) = (file.clone(), config.clone());
        let kept = tokio::task::spawn_blocking(move || keep_home(&file, &config)).await;
        if let Ok(Err(error)) = kept {
            tracing::warn!(%error, "radio_home_channel_not_saved");
        }
    }
}

/// Save the channel in `file`, if there is one, as the radio's own.
fn keep_home(file: &Path, config: &Path) -> Result<(), String> {
    use serde_norway::Value as Yaml;

    // It says where the radio is until it is replaced, whatever its age.
    let home = match read_fresh_from::<RadioHome>(file, "radio-home", SystemTime::now()) {
        Reading::Fresh(home) | Reading::Stale(home) => home,
        Reading::Absent => return Ok(()),
        Reading::Malformed(e) => return Err(e),
    };
    let channel = home.channel;
    update_config(config, |root| {
        section_path(root, &["video", "wfb"])
            .insert("fleet_channel".into(), Yaml::Number(channel.into()));
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    tracing::info!(channel, "radio_home_channel_saved");
    std::fs::remove_file(file).map_err(|e| e.to_string())
}

#[cfg(all(test, unix))]
mod tests;
