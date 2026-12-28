//! Restarting the autopilot so that it takes the system id written to it.
//!
//! Only for the slot of a fleet this drone joined, where nobody stands beside
//! each drone to switch it off and on. It happens once for a written id: the
//! attempt is recorded before the command goes out and outlives this process
//! and the computer, so an autopilot that comes back on its old id is not
//! restarted again. The record ends when the autopilot's HEARTBEAT carries the
//! id; the parameter list is no proof, as it shows the new number at once.
//!
//! It waits while the drone is or may be in the air, and while anybody uses it
//! ([`Wait`]).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ados_control_core::state::AppState;
use ados_control_flight::routes::command::restart_autopilot;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long nobody may have used the flight controller, and how long a vehicle
/// that does not say it is on the ground must have been disarmed.
pub(super) const QUIET_FOR: Duration = Duration::from_secs(30);

/// How long the autopilot has to come back with the new id.
const BACK_WITHIN: Duration = Duration::from_secs(60);

/// What the restart waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    Link,
    Armed,
    Flying,
    /// It does not say whether it is on the ground.
    Disarmed,
    InUse,
    Transfer,
    Calibration,
}

impl Wait {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Link => "until the autopilot's link is steady",
            Self::Armed => "until the drone is disarmed",
            Self::Flying => "until the drone is on the ground",
            Self::Disarmed => "until the drone has been disarmed for 30 seconds",
            Self::InUse => "until nobody has flown or changed the drone for 30 seconds",
            Self::Transfer => "until a transfer with the autopilot has been over for 30 seconds",
            Self::Calibration => "until the calibration is finished",
        }
    }
}

/// Why the autopilot may not be restarted now; `None` when it may.
/// `disarmed_for` is how long it is known to have been disarmed.
pub(super) fn waits_for(
    snapshot: Option<&Value>,
    disarmed_for: Option<Duration>,
    pilot_in_use: bool,
) -> Option<Wait> {
    let Some(state) = snapshot else {
        return Some(Wait::Link);
    };
    if state["fc_connected"] != true {
        return Some(Wait::Link);
    }
    let Some(disarmed_for) = disarmed_for else {
        return Some(Wait::Armed);
    };
    match state["landed_state"].as_str() {
        Some("on_ground") => {}
        Some("in_air" | "takeoff" | "landing") => return Some(Wait::Flying),
        _ if disarmed_for < QUIET_FOR => return Some(Wait::Disarmed),
        _ => {}
    }
    if pilot_in_use {
        return Some(Wait::InUse);
    }
    if state["param_priming"] == true {
        return Some(Wait::Transfer);
    }
    match state.get("fc_client_use") {
        // A router that just started has not seen what went before.
        Some(Value::Null) => {
            let up = state["service_uptime"].as_f64().unwrap_or_default();
            (up < QUIET_FOR.as_secs_f64()).then_some(Wait::Link)
        }
        Some(used) => {
            let recent = used["age_ms"]
                .as_u64()
                .is_none_or(|ms| Duration::from_millis(ms) < QUIET_FOR);
            let wait = match used["kind"].as_str() {
                Some("transfer") => Wait::Transfer,
                Some("calibration") => Wait::Calibration,
                _ => Wait::InUse,
            };
            recent.then_some(wait)
        }
        None => Some(Wait::Link),
    }
}

/// The one attempt made for an id.
#[derive(Debug, Serialize, Deserialize)]
struct Attempt {
    target: u8,
}

/// How far taking an id is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Waits(Wait),
    Restarting,
    /// It was restarted and does not use the id.
    Failed,
}

pub(super) struct Restarter {
    /// Where the attempt is recorded.
    record: PathBuf,
    disarmed_since: Option<Instant>,
    /// When this process sent the restart.
    sent: Option<Instant>,
}

impl Restarter {
    pub(super) fn new(record: PathBuf) -> Self {
        Self {
            record,
            disarmed_since: None,
            sent: None,
        }
    }

    /// Whether the vehicle counts as armed now.
    pub(super) fn note_armed(&mut self, armed: bool, now: Instant) {
        self.disarmed_since = match armed {
            true => None,
            false => self.disarmed_since.or(Some(now)),
        };
    }

    /// The autopilot's HEARTBEAT carries the id it should: the attempt is over.
    pub(super) fn arrived(&mut self) {
        self.sent = None;
        self.forget();
    }

    fn forget(&self) {
        match std::fs::remove_file(&self.record) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(error = %e, "fc_identity_restart_record_not_removed");
            }
            _ => {}
        }
    }

    /// How the attempt made for `target` stands; `None` when none was made.
    pub(super) fn attempt(&self, target: u8, now: Instant) -> Option<Step> {
        let body = std::fs::read(&self.record).ok()?;
        // One that cannot be read may be for this id: never a second restart.
        let of = serde_json::from_slice::<Attempt>(&body).map_or(target, |a| a.target);
        if of != target {
            return None;
        }
        let running = |at| now.saturating_duration_since(at) < BACK_WITHIN;
        Some(match self.sent.is_some_and(running) {
            true => Step::Restarting,
            false => Step::Failed,
        })
    }

    /// Restart the autopilot, which stores `target`, unless it has to wait.
    pub(super) async fn restart(&mut self, state: &AppState, target: u8, now: Instant) -> Step {
        let disarmed_for = self
            .disarmed_since
            .map(|at| now.saturating_duration_since(at));
        let snapshot = state.state.snapshot();
        let pilot_in_use = ados_control_flight::routes::pilot::command::in_use(state);
        if let Some(wait) = waits_for(snapshot.as_ref(), disarmed_for, pilot_in_use) {
            return Step::Waits(wait);
        }
        let recorded = serde_json::to_vec(&Attempt { target })
            .map_err(std::io::Error::other)
            .and_then(|body| ados_protocol::sidecar::write_durable(&self.record, &body));
        if let Err(e) = recorded {
            tracing::error!(error = %e, "fc_identity_restart_not_recorded");
            return Step::Waits(Wait::Link);
        }
        tracing::warn!(
            target_system_id = target,
            "fc_identity_restarting_autopilot"
        );
        match restart_autopilot(state).await {
            Ok(true) => {
                self.sent = Some(now);
                Step::Restarting
            }
            Ok(false) => {
                tracing::error!("fc_identity_restart_refused_by_autopilot");
                Step::Failed
            }
            // Nothing went out, so the attempt is still to be made.
            Err(why) => {
                tracing::info!(%why, "fc_identity_restart_not_sent");
                self.forget();
                Step::Waits(Wait::Link)
            }
        }
    }
}
