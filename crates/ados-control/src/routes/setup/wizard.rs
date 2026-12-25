//! What the operator told the setup wizard, which no probe can derive: that it
//! is finished or dismissed, the steps deferred, the one-shot prompts
//! acknowledged, and every step that was ever complete. One small JSON file
//! under the agent's state directory.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ados_control_core::probe::offload;
use ados_control_core::routes::detail;
use ados_control_core::state::AppState;
use ados_protocol::sidecar::write_atomic;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::SetupAck;

/// The steps an operator may name.
const STEP_IDS: [&str; 10] = [
    "welcome",
    "profile",
    "region",
    "hardware_check",
    "mavlink",
    "video",
    "ground_receiver",
    "display",
    "remote_access",
    "finish",
];

/// The prompts a client may acknowledge.
const NUDGE_IDS: [&str; 1] = ["cloud_posture_default_changed"];

/// The stored state. A field that is not what it should be reads as empty, so
/// one bad value never loses the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wizard {
    #[serde(default, deserialize_with = "text_set")]
    pub acked_nudges: BTreeSet<String>,
    /// Steps seen complete at any time: the progress shown never drops because
    /// a link is briefly down.
    #[serde(default, deserialize_with = "step_set")]
    pub ever_completed_steps: BTreeSet<String>,
    #[serde(default, deserialize_with = "flag")]
    pub setup_finalized: bool,
    /// Dismissed to Home without finishing.
    #[serde(default, deserialize_with = "flag")]
    pub setup_skipped: bool,
    #[serde(default, deserialize_with = "step_set")]
    pub skipped_steps: BTreeSet<String>,
}

fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(d)? == Value::Bool(true))
}

fn text_set<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeSet<String>, D::Error> {
    let value = Value::deserialize(d)?;
    let items = value.as_array().map_or(&[][..], Vec::as_slice);
    Ok(items
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect())
}

/// Step ids no wizard has any more are dropped.
fn step_set<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeSet<String>, D::Error> {
    let mut set = text_set(d)?;
    set.retain(|id| STEP_IDS.contains(&id.as_str()));
    Ok(set)
}

fn state_path(var_dir: &Path) -> PathBuf {
    var_dir.join("setup").join("state.json")
}

/// Every change is a read, an edit and a write of one file.
static CHANGES: Mutex<()> = Mutex::new(());

/// The stored state; an absent or unreadable file is the defaults.
pub fn read(var_dir: &Path) -> Wizard {
    std::fs::read(state_path(var_dir))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

/// Apply `edit` and store the result when it changed anything. The new state is
/// returned either way, with why it could not be stored.
fn change(var_dir: &Path, edit: impl FnOnce(&mut Wizard)) -> (Wizard, std::io::Result<()>) {
    let _one_at_a_time = CHANGES.lock();
    let before = read(var_dir);
    let mut after = before.clone();
    edit(&mut after);
    let path = state_path(var_dir);
    if after == before && path.exists() {
        return (after, Ok(()));
    }
    let stored = store(&path, &after);
    (after, stored)
}

fn store(path: &Path, wizard: &Wizard) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut body = serde_json::to_vec(wizard)?;
    body.push(b'\n');
    write_atomic(path, &body, 0o644)
}

/// Add `complete` to the steps ever completed. Best-effort on disk: the
/// returned state holds them whether or not they were stored.
pub fn record_complete(var_dir: &Path, complete: &BTreeSet<String>) -> Wizard {
    let known = read(var_dir);
    if complete.is_subset(&known.ever_completed_steps) {
        return known;
    }
    let (wizard, stored) = change(var_dir, |w| {
        w.ever_completed_steps.extend(complete.iter().cloned());
    });
    if let Err(error) = stored {
        tracing::debug!(%error, "completed setup steps not stored");
    }
    wizard
}

// ---------------------------------------------------------------------------
// Routes.
// ---------------------------------------------------------------------------

#[allow(clippy::result_large_err)]
async fn save(
    state: &AppState,
    edit: impl FnOnce(&mut Wizard) + Send + 'static,
) -> Result<Json<SetupAck>, Response> {
    let paths = std::sync::Arc::clone(&state.paths);
    match offload(move || change(&paths.var_dir, edit).1).await {
        Some(Ok(())) => Ok(Json(SetupAck { ok: true })),
        outcome => {
            let error = match outcome {
                Some(Err(e)) => e.to_string(),
                _ => "the write did not finish".to_string(),
            };
            Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("setup state not saved: {error}"),
            ))
        }
    }
}

/// `POST /api/v1/setup/finish`: the wizard is complete. Clears an earlier
/// dismissal.
#[allow(clippy::result_large_err)]
pub async fn finish(State(state): State<AppState>) -> Result<Json<SetupAck>, Response> {
    save(&state, |w| {
        w.setup_finalized = true;
        w.setup_skipped = false;
    })
    .await
}

/// `POST /api/v1/setup/skip`: leave the wizard for Home, to resume later.
#[allow(clippy::result_large_err)]
pub async fn skip(State(state): State<AppState>) -> Result<Json<SetupAck>, Response> {
    save(&state, |w| w.setup_skipped = true).await
}

/// `POST /api/v1/setup/reset`: run setup again from the start.
#[allow(clippy::result_large_err)]
pub async fn reset(State(state): State<AppState>) -> Result<Json<SetupAck>, Response> {
    save(&state, |w| *w = Wizard::default()).await
}

/// `POST /api/v1/setup/step/{step_id}/skip`: defer one step.
#[allow(clippy::result_large_err)]
pub async fn skip_step(
    State(state): State<AppState>,
    UrlPath(step_id): UrlPath<String>,
) -> Result<Json<SetupAck>, Response> {
    if !STEP_IDS.contains(&step_id.as_str()) {
        let message = format!("Unknown step id: {step_id}");
        return Err(detail(StatusCode::NOT_FOUND, message));
    }
    if matches!(step_id.as_str(), "welcome" | "finish") {
        let message = format!("Step '{step_id}' cannot be skipped");
        return Err(detail(StatusCode::BAD_REQUEST, message));
    }
    save(&state, |w| {
        w.skipped_steps.insert(step_id);
    })
    .await
}

/// `GET /api/v1/setup/nudges`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AckedNudges {
    pub acked: BTreeSet<String>,
}

/// `GET /api/v1/setup/nudges`: the prompts already acknowledged. Kept here so
/// they stay acknowledged on every browser.
pub async fn nudges(State(state): State<AppState>) -> Json<AckedNudges> {
    Json(AckedNudges {
        acked: read(&state.paths.var_dir).acked_nudges,
    })
}

/// `POST /api/v1/setup/nudges/{nudge_id}/ack`. Best-effort on disk: the prompt
/// is dismissed even on a read-only filesystem.
#[allow(clippy::result_large_err)]
pub async fn ack_nudge(
    State(state): State<AppState>,
    UrlPath(nudge_id): UrlPath<String>,
) -> Result<Json<SetupAck>, Response> {
    if !NUDGE_IDS.contains(&nudge_id.as_str()) {
        let message = format!("Unknown nudge id: {nudge_id}");
        return Err(detail(StatusCode::NOT_FOUND, message));
    }
    let acked = save(&state, |w| {
        w.acked_nudges.insert(nudge_id);
    })
    .await;
    if acked.is_err() {
        tracing::warn!("acknowledged prompt not stored");
    }
    Ok(Json(SetupAck { ok: true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn what_the_operator_said_survives_every_other_change() {
        let dir = tempfile::tempdir().unwrap();
        let var = dir.path();
        assert_eq!(read(var), Wizard::default());
        let _ = change(var, |w| {
            w.acked_nudges
                .insert("cloud_posture_default_changed".into());
        });
        let _ = change(var, |w| w.setup_finalized = true);
        let done = record_complete(var, &steps(&["mavlink"]));
        assert!(done.setup_finalized);
        assert_eq!(done.acked_nudges.len(), 1);
        assert_eq!(read(var), done);
        // A step that is no longer complete stays counted.
        let later = record_complete(var, &steps(&["video"]));
        assert_eq!(later.ever_completed_steps, steps(&["mavlink", "video"]));
    }

    #[test]
    fn a_damaged_field_reads_as_empty_without_losing_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = r#"{"setup_finalized": true, "acked_nudges": "x",
                       "skipped_steps": ["video", "retired_step", 4]}"#;
        std::fs::write(&path, body).unwrap();
        let w = read(dir.path());
        assert!(w.setup_finalized);
        assert!(w.acked_nudges.is_empty());
        assert_eq!(w.skipped_steps, steps(&["video"]));
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read(dir.path()), Wizard::default());
    }

    #[test]
    fn an_unwritable_store_still_answers_with_the_new_state() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the directory should be.
        std::fs::write(dir.path().join("setup"), "").unwrap();
        let w = record_complete(dir.path(), &steps(&["video"]));
        assert_eq!(w.ever_completed_steps, steps(&["video"]));
        assert!(change(dir.path(), |w| w.setup_skipped = true).1.is_err());
    }
}
