//! The hardware check: one row per component this profile cares about.
//!
//! A sweep lists buses, asks the camera tools and reads sysfs, too much for a
//! poll, so its result is stored under the agent's state directory and served
//! while it is recent and was taken for the same profile and role. The operator's
//! rescan always sweeps.

mod facts;
mod items;
mod panel;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ados_control_core::state::AppState;
use ados_protocol::sidecar::write_atomic;
use axum::extract::State;
use axum::Json;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use self::facts::Facts;
pub use self::facts::Fc;
use super::model::{GroundRole, SetupStepState};
use super::model::{HardwareCheckItem, HardwareCheckStatus, HardwareState, WizardProfile};
use super::{now_iso, Config};

/// Long enough to serve several polls, short enough that a cable plugged in
/// during a test shows up.
const REUSE: Duration = Duration::from_secs(30);

/// The profile and receive role a sweep is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subject {
    profile: WizardProfile,
    /// A ground station's role; `None` for any other profile.
    role: Option<GroundRole>,
}

impl Subject {
    /// A profile with no sweep of its own is swept as a drone.
    pub fn new(profile: &str, role: &str) -> Self {
        let profile = WizardProfile::parse(profile).unwrap_or(WizardProfile::Drone);
        let role = GroundRole::parse(role).unwrap_or(GroundRole::Direct);
        Self {
            profile,
            role: (profile == WizardProfile::GroundStation).then_some(role),
        }
    }

    /// The profile this node runs, a recorded detection included.
    fn of(state: &AppState) -> Self {
        let config = Config::read(&state.paths.config);
        let explicit = config.text("/agent/profile");
        let recorded = matches!(explicit, "" | "auto")
            .then(|| ados_config::read_profile_conf_value(&state.pairing_paths.profile_conf))
            .flatten();
        let profile = recorded.as_deref().unwrap_or(explicit);
        Self::new(profile, config.text("/ground_station/role"))
    }

    fn role_name(self) -> &'static str {
        self.role.map_or("", GroundRole::as_str)
    }
}

/// `GET /api/v1/setup/hardware-check`.
pub async fn get(State(state): State<AppState>) -> Json<HardwareCheckStatus> {
    let subject = Subject::of(&state);
    Json(recent(&state, subject).await)
}

/// `POST /api/v1/setup/hardware-check/refresh`: sweep now, for hardware just
/// plugged in.
pub async fn refresh(State(state): State<AppState>) -> Json<HardwareCheckStatus> {
    let subject = Subject::of(&state);
    Json(sweep(&state, subject).await)
}

/// The stored sweep while it is recent and is of `subject`, else a new one.
pub async fn recent(state: &AppState, subject: Subject) -> HardwareCheckStatus {
    match read(&state.paths.var_dir) {
        Some(stored) if is_of(&stored, subject) && is_recent(&stored) => stored,
        _ => sweep(state, subject).await,
    }
}

async fn sweep(state: &AppState, subject: Subject) -> HardwareCheckStatus {
    let facts = Facts::gather(state, subject.profile).await;
    let status = HardwareCheckStatus {
        profile: subject.profile.as_str().to_string(),
        ground_role: subject.role_name().to_string(),
        items: rows(&facts, subject),
        last_run: now_iso(),
    };
    if let Err(error) = write(&state.paths.var_dir, &status) {
        tracing::warn!(%error, "hardware check not stored");
    }
    status
}

fn rows(facts: &Facts, subject: Subject) -> Vec<HardwareCheckItem> {
    match subject.profile {
        WizardProfile::Drone => vec![
            items::board(facts),
            items::flight_controller(facts),
            items::camera(facts),
            items::uplink(facts),
            items::radio(facts, false),
            items::modem(facts),
            items::gps(facts),
        ],
        WizardProfile::Visor => vec![
            items::board(facts),
            items::flight_controller(facts),
            items::camera(facts),
            items::gps(facts),
            items::oled(facts),
            items::panel(facts),
            items::buttons(facts),
            items::uplink(facts),
        ],
        WizardProfile::GroundStation => vec![
            items::board(facts),
            items::radio(facts, true),
            items::mesh_dongle(facts, subject.role != Some(GroundRole::Direct)),
            items::oled(facts),
            items::panel(facts),
            items::buttons(facts),
            items::hdmi(facts),
            items::joystick(facts),
            items::uplink(facts),
        ],
    }
}

/// The wizard's hardware step: complete once every required component is
/// there, with a sentence saying so.
pub fn step(check: &HardwareCheckStatus) -> (SetupStepState, String) {
    let required: Vec<_> = check.items.iter().filter(|i| i.required).collect();
    let found = required
        .iter()
        .filter(|i| i.state == HardwareState::Ok)
        .count();
    let all = required.len();
    match (found, all) {
        (_, 0) => (SetupStepState::Complete, "Hardware check passed.".into()),
        (found, all) if found == all => (
            SetupStepState::Complete,
            format!("All {all} required components detected."),
        ),
        _ => (
            SetupStepState::NeedsAction,
            format!("{found} of {all} required components detected."),
        ),
    }
}

// ---------------------------------------------------------------------------
// The stored sweep. `ados hardware show` reads this file.
// ---------------------------------------------------------------------------

fn stored_at(var_dir: &Path) -> PathBuf {
    var_dir.join("setup").join("hardware-state.json")
}

fn read(var_dir: &Path) -> Option<HardwareCheckStatus> {
    let raw = std::fs::read(stored_at(var_dir)).ok()?;
    serde_json::from_slice(&raw)
        .inspect_err(|error| tracing::warn!(%error, "stored hardware check unreadable"))
        .ok()
}

fn write(var_dir: &Path, status: &HardwareCheckStatus) -> std::io::Result<()> {
    std::fs::create_dir_all(var_dir.join("setup"))?;
    let mut body = serde_json::to_vec(&serde_json::to_value(status)?)?;
    body.push(b'\n');
    write_atomic(&stored_at(var_dir), &body, 0o644)
}

fn is_of(status: &HardwareCheckStatus, subject: Subject) -> bool {
    status.profile == subject.profile.as_str() && status.ground_role == subject.role_name()
}

/// Whether it was taken inside [`REUSE`]. One from the future is not: the clock
/// moved.
fn is_recent(status: &HardwareCheckStatus) -> bool {
    OffsetDateTime::parse(&status.last_run, &Rfc3339).is_ok_and(|at| {
        let age = OffsetDateTime::now_utc() - at;
        !age.is_negative() && age < REUSE
    })
}

#[cfg(test)]
mod tests;
