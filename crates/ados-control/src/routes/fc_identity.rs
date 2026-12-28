//! Give this aircraft a MAVLink identity of its own.
//!
//! ## What it is for
//!
//! Autopilots leave the factory on the same system id. This station's own
//! screens and Mission Control name a drone by its device id and tell two on one
//! id apart, but a third-party ground station knows a drone by that number alone
//! and is refused while several use it. The rule for what each aircraft should
//! carry is settled in `ados_groundlink::fleet_identity_policy`. This is the part
//! that acts on it.
//!
//! ## When it writes
//!
//! Acting means writing the autopilot's system-id parameter (`SYSID_THISMAV`,
//! `MAV_SYSID` on ArduPilot 4.7+, `MAV_SYS_ID` on PX4). The switch is
//! `mavlink.adopt_slot_system_id`, off by default: a drone that is in no fleet
//! keeps the id its owner gave it. Joining a ground station's fleet turns it on,
//! unless the operator set it either way.
//!
//! A reconciler ([`spawn_reconciler`]) evaluates the decision every
//! [`IDENTITY_RECONCILE_INTERVAL`] whether or not the write is allowed, and
//! records the outcome in `/run/ados/fc-identity.json`, so an operator can see
//! what would happen before letting it happen. It writes only when the switch is
//! on and the vehicle is not treated as armed, through the same PARAM_SET path
//! the parameter route uses. It is the only writer of the identity parameter:
//! the REST parameter route refuses it.
//!
//! ## When the id applies
//!
//! Either firmware takes the new id at its next start, so a restart is due until
//! the autopilot's HEARTBEAT carries it. In a fleet this drone joined, this
//! restarts the autopilot itself, once and only when nothing can be hurt by it
//! ([`restart`]). Elsewhere the slot was given by hand, and the restart is left
//! to whoever did that.

mod restart;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use ados_groundlink::fleet_identity_policy::{
    decide_identity, system_id_for_slot, IdentityDecision,
};
use ados_protocol::armed::vehicle_treated_as_armed;
use ados_protocol::fleet_join::{FleetMembership, MEMBERSHIP_FILE};
use axum::http::StatusCode;
use serde_json::{json, Value};

use ados_control_core::sidecar::read_object;
use ados_control_core::state::AppState;

pub use restart::Wait;
use restart::{Restarter, Step};

/// Version of the `/run/ados/fc-identity.json` sidecar body.
pub const SIDECAR_VERSION: u32 = 1;

/// The sidecar file name under the run directory.
const SIDECAR_FILE: &str = ados_protocol::paths::FC_IDENTITY_JSON;

/// How often the aircraft's identity is reconciled.
///
/// Slow on purpose. A slot changes at pair time and an identity follows it, so
/// this catches a boot or a re-pair rather than anything faster, and the
/// steady state must cost nothing on a companion that has flying to do.
pub const IDENTITY_RECONCILE_INTERVAL: Duration = Duration::from_secs(60);

/// How often while the drone is taking an id.
const PENDING_INTERVAL: Duration = Duration::from_secs(5);

/// Where the one restart made for an id is recorded, across restarts of this
/// service and of the computer.
const RESTART_RECORD: &str = "/var/lib/ados/fc-identity-restart.json";

/// Config key gating the write. Absent or false means observe only.
const ENABLE_KEY: &[&str] = &["mavlink", "adopt_slot_system_id"];

/// Config key holding this node's issued fleet slot.
const SLOT_KEY: &[&str] = &["video", "wfb", "fleet_slot"];

/// What the reconciler concluded on one tick, for reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityOutcome {
    /// Nothing to do.
    Settled,
    /// A change is wanted and the write is allowed; the autopilot stores the
    /// parameter and needs a reboot for it to take effect.
    Written { target: u8 },
    /// A change is wanted but the write is switched off. Reported so the gap
    /// between what is wanted and what is permitted is visible rather than
    /// silent.
    WouldWrite { target: u8 },
    /// A change is wanted but the aircraft is armed.
    DeferredArmed { target: u8 },
    /// Nothing could be decided: no slot, an unusable one, or the autopilot has
    /// not reported its current id.
    Undecided(&'static str),
    /// The write cannot be made yet: the autopilot is not connected or has not
    /// listed its parameters.
    NotReady { target: u8 },
    /// The write was attempted and the autopilot did not take it.
    WriteFailed { target: u8 },
    /// The parameter was written and the restart for it waits.
    RestartWaits { target: u8, wait: Wait },
    /// The autopilot restarts to take the id.
    Restarting { target: u8 },
    /// It was restarted and does not use the id.
    RestartFailed { target: u8 },
}

impl IdentityOutcome {
    /// The outcome as the sidecar carries it.
    fn label(&self) -> &'static str {
        match self {
            Self::Settled => "in_sync",
            Self::Written { .. } => "written",
            Self::WouldWrite { .. } => "disabled",
            Self::DeferredArmed { .. } => "deferred_armed",
            Self::Undecided(_) | Self::NotReady { .. } => "waiting",
            Self::WriteFailed { .. } => "error",
            Self::RestartWaits { .. } => "restart_waiting",
            Self::Restarting { .. } => "restarting",
            Self::RestartFailed { .. } => "restart_failed",
        }
    }

    /// What an operator reads about it; `None` when there is nothing to know.
    fn note(&self) -> Option<String> {
        let waits = |target, what| Some(format!("Taking slot number {target}: waits {what}."));
        match self {
            Self::Settled | Self::WouldWrite { .. } | Self::Undecided(_) => None,
            Self::Written { target } => Some(format!(
                "Switch the autopilot off and on so that it takes slot number {target}."
            )),
            Self::DeferredArmed { target } => waits(target, Wait::Armed.text()),
            Self::NotReady { target } => waits(target, "for the autopilot's parameters"),
            Self::WriteFailed { target } => Some(format!(
                "The autopilot did not store slot number {target} as its system id."
            )),
            Self::RestartWaits { target, wait } => waits(target, wait.text()),
            Self::Restarting { target } => Some(format!(
                "Taking slot number {target}: restarting the autopilot."
            )),
            Self::RestartFailed { target } => Some(format!(
                "The autopilot was restarted and still does not use slot number {target}. \
                 It will not be restarted again: set its system id by hand."
            )),
        }
    }

    /// Whether the next look should come soon.
    fn pending(&self) -> bool {
        matches!(
            self,
            Self::DeferredArmed { .. }
                | Self::NotReady { .. }
                | Self::RestartWaits { .. }
                | Self::Restarting { .. }
        )
    }
}

/// Pluck a nested value out of a config document.
fn nested<'a>(cfg: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(cfg, |node, key| node.get(*key))
}

/// Whether the operator has switched the write on.
pub fn write_enabled(cfg: &Value) -> bool {
    nested(cfg, ENABLE_KEY)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// This node's issued fleet slot, if it has one.
///
/// Zero reads as absent rather than as slot zero: it is the unset value the
/// config ships with, and slot zero is not issuable.
pub fn configured_slot(cfg: &Value) -> Option<u8> {
    let raw = nested(cfg, SLOT_KEY).and_then(Value::as_u64)?;
    match u8::try_from(raw).ok()? {
        0 => None,
        s => Some(s),
    }
}

/// Decide what this tick should do, without doing any of it.
///
/// Pure over its inputs so every branch — including the ones that need an armed
/// aircraft or a missing parameter — is reachable in a test rather than only on
/// a bench.
pub fn decide_tick(cfg: &Value, current_sysid: Option<u8>, armed: bool) -> IdentityOutcome {
    let Some(current) = current_sysid else {
        // The autopilot has not told us what it currently is. Writing an
        // identity without knowing the present one would mean rebooting an
        // autopilot to change something that might already be right.
        return IdentityOutcome::Undecided("the autopilot has not reported its system id");
    };
    match decide_identity(configured_slot(cfg), current, armed) {
        IdentityDecision::AlreadyCorrect => IdentityOutcome::Settled,
        IdentityDecision::NoSlot => IdentityOutcome::Undecided("no fleet slot has been issued"),
        IdentityDecision::UnusableSlot { .. } => {
            IdentityOutcome::Undecided("the issued slot cannot be a system id")
        }
        IdentityDecision::DeferredArmed { target } => IdentityOutcome::DeferredArmed { target },
        IdentityDecision::Adopt { target } => {
            if write_enabled(cfg) {
                IdentityOutcome::Written { target }
            } else {
                IdentityOutcome::WouldWrite { target }
            }
        }
    }
}

/// Report one tick's outcome.
///
/// A wanted-but-not-permitted change is logged at info rather than swallowed,
/// because the whole point of running the decision while the write is off is
/// that somebody can see what it would do.
pub fn report(outcome: &IdentityOutcome) {
    match outcome {
        IdentityOutcome::Settled => {}
        IdentityOutcome::Written { target } => tracing::warn!(
            target_system_id = target,
            param = ?ados_control_core::fc_target::SYSID_PARAMS,
            "fc_identity_written_reboot_required"
        ),
        IdentityOutcome::WouldWrite { target } => tracing::info!(
            target_system_id = target,
            "fc_identity_change_wanted_but_writes_are_disabled"
        ),
        IdentityOutcome::DeferredArmed { target } => tracing::info!(
            target_system_id = target,
            "fc_identity_change_deferred_while_armed"
        ),
        IdentityOutcome::NotReady { target } => tracing::info!(
            target_system_id = target,
            "fc_identity_change_waits_for_the_autopilots_parameters"
        ),
        IdentityOutcome::Undecided(why) => {
            tracing::debug!(reason = %why, "fc_identity_undecided")
        }
        IdentityOutcome::RestartWaits { target, wait } => tracing::info!(
            target_system_id = target,
            ?wait,
            "fc_identity_restart_waits"
        ),
        IdentityOutcome::Restarting { target } => {
            tracing::info!(target_system_id = target, "fc_identity_restarting")
        }
        IdentityOutcome::RestartFailed { target } => tracing::error!(
            target_system_id = target,
            "fc_identity_not_taken_after_restart"
        ),
        IdentityOutcome::WriteFailed { target } => tracing::error!(
            target_system_id = target,
            "fc_identity_write_refused_by_autopilot"
        ),
    }
}

/// Start the identity reconciler on the current runtime.
///
/// Ticks every [`IDENTITY_RECONCILE_INTERVAL`], and every [`PENDING_INTERVAL`]
/// while an id is being taken; each tick decides, writes and restarts when
/// permitted, and records the outcome in `<run_dir>/fc-identity.json`, the same
/// run directory full status reads it back from.
pub fn spawn_reconciler(state: AppState) {
    tokio::spawn(async move {
        let mut reconciler = Reconciler {
            sidecar: state.paths.run_dir.join(SIDECAR_FILE),
            membership: MEMBERSHIP_FILE.into(),
            restarter: Restarter::new(RESTART_RECORD.into()),
            pending: false,
        };
        loop {
            reconciler.tick(&state, Instant::now()).await;
            let pause = match reconciler.pending {
                true => PENDING_INTERVAL,
                false => IDENTITY_RECONCILE_INTERVAL,
            };
            tokio::time::sleep(pause).await;
        }
    });
}

/// What the last tick left for an operator to read, from the sidecar under
/// `run_dir`.
pub fn recorded_note(run_dir: &Path) -> Option<String> {
    let path = run_dir.join(SIDECAR_FILE);
    let body = read_object(&path, "fc-identity", SystemTime::now())?;
    Some(body.get("note")?.as_str()?.to_owned())
}

/// The node config as a JSON value; an absent or unreadable file reads empty,
/// which leaves the write switched off.
fn read_config(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_norway::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

/// The id latched from the autopilot's HEARTBEAT on a fresh snapshot.
fn heard_system_id(snapshot: Option<&Value>) -> Option<u8> {
    snapshot
        .and_then(|s| s.get("fc_system_id"))
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| v != 0)
}

/// The system id the autopilot currently carries: the one heard, else the cached
/// system-id parameter.
fn current_system_id(state: &AppState, snapshot: Option<&Value>) -> Option<u8> {
    heard_system_id(snapshot).or_else(|| {
        ados_control_core::fc_target::cached_sysid_param(&state.params_path)
            .map(|(_, id)| id)
            .filter(|v| v.fract() == 0.0 && (1.0..=255.0).contains(v))
            .map(|v| v as u8)
    })
}

/// The system id the decision wants the autopilot to carry, when it has one.
fn wanted_system_id(outcome: &IdentityOutcome, current: Option<u8>) -> Option<u8> {
    match outcome {
        IdentityOutcome::Settled => current,
        IdentityOutcome::Written { target }
        | IdentityOutcome::WouldWrite { target }
        | IdentityOutcome::DeferredArmed { target }
        | IdentityOutcome::NotReady { target }
        | IdentityOutcome::RestartWaits { target, .. }
        | IdentityOutcome::Restarting { target }
        | IdentityOutcome::RestartFailed { target }
        | IdentityOutcome::WriteFailed { target } => Some(*target),
        IdentityOutcome::Undecided(_) => None,
    }
}

/// Write `target` to the autopilot under the name its own parameter list gives
/// the system id. One that stores it already is not written again: it only has
/// to restart.
async fn write_identity(state: &AppState, target: u8) -> IdentityOutcome {
    let stored = ados_control_core::fc_target::cached_sysid_param(&state.params_path);
    let Some((param, value)) = stored else {
        return IdentityOutcome::NotReady { target };
    };
    if value == f64::from(target) {
        return IdentityOutcome::Written { target };
    }
    let sent =
        ados_control_flight::routes::params_write::send_param_set(state, param, f64::from(target));
    match sent.await {
        Ok((true, _)) => IdentityOutcome::Written { target },
        // The parameter's type is not listed yet, or the link is down.
        Err(refused)
            if matches!(
                refused.status(),
                StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE
            ) =>
        {
            IdentityOutcome::NotReady { target }
        }
        Ok((false, _)) | Err(_) => IdentityOutcome::WriteFailed { target },
    }
}

struct Reconciler {
    sidecar: PathBuf,
    /// The fleet this drone joined.
    membership: PathBuf,
    restarter: Restarter,
    /// The last tick left an id on its way.
    pending: bool,
}

impl Reconciler {
    /// Take `target`: write it, and in a joined fleet restart the autopilot for
    /// it.
    async fn take(&mut self, state: &AppState, target: u8, now: Instant) -> IdentityOutcome {
        // An id a restart did not bring is not written again either: something
        // on the autopilot sets it back.
        let step = match self.restarter.attempt(target, now) {
            Some(step) => step,
            None => match write_identity(state, target).await {
                IdentityOutcome::Written { .. } if self.joined_on(target) => {
                    self.restarter.restart(state, target, now).await
                }
                other => return other,
            },
        };
        match step {
            Step::Waits(wait) => IdentityOutcome::RestartWaits { target, wait },
            Step::Restarting => IdentityOutcome::Restarting { target },
            Step::Failed => IdentityOutcome::RestartFailed { target },
        }
    }

    /// Whether the slot behind `target` came with a fleet this drone joined.
    fn joined_on(&self, target: u8) -> bool {
        FleetMembership::load(&self.membership)
            .is_some_and(|fleet| system_id_for_slot(fleet.slot) == Some(target))
    }

    /// Run one reconcile tick and record its outcome in the sidecar. Returns the
    /// recorded body.
    async fn tick(&mut self, state: &AppState, now: Instant) -> Value {
        let cfg = read_config(&state.pairing_paths.config);
        let enabled = write_enabled(&cfg);
        let snapshot_at = state.state.snapshot_at();
        let armed = vehicle_treated_as_armed(snapshot_at.clone());
        let snapshot = snapshot_at.as_ref().map(|(_, v)| v);
        let current = current_system_id(state, snapshot);
        self.restarter.note_armed(armed, now);
        let wanted_here = configured_slot(&cfg).and_then(system_id_for_slot);
        if wanted_here.is_some() && heard_system_id(snapshot) == wanted_here {
            self.restarter.arrived();
        }

        let decided = decide_tick(&cfg, current, armed);
        let wanted = wanted_system_id(&decided, current);
        let outcome = match (decided, wanted_here) {
            // Its link is down while it restarts, which reads as armed or as the
            // stored number.
            (decided, Some(target)) if enabled && heard_system_id(snapshot) != Some(target) => {
                match (self.restarter.attempt(target, now), decided) {
                    (Some(Step::Restarting), _) => IdentityOutcome::Restarting { target },
                    (_, IdentityOutcome::Written { target }) => self.take(state, target, now).await,
                    (_, other) => other,
                }
            }
            (decided, _) => decided,
        };
        let label = if enabled { outcome.label() } else { "disabled" };
        self.pending = enabled && outcome.pending();
        report(&outcome);

        let body = json!({
            "version": SIDECAR_VERSION,
            "enabled": enabled,
            "outcome": label,
            "wanted_system_id": wanted,
            "current_system_id": current,
            "note": outcome.note().filter(|_| enabled),
            "at_ms": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        });
        match serde_json::to_vec(&body) {
            Ok(bytes) => {
                if let Err(e) = ados_protocol::sidecar::write_durable(&self.sidecar, &bytes) {
                    tracing::warn!(path = %self.sidecar.display(), error = %e, "fc_identity_sidecar_write_failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "fc_identity_sidecar_encode_failed"),
        }
        body
    }
}

#[cfg(test)]
mod tests;
