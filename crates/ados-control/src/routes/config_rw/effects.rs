//! What a config write does beyond the file: the markers and unit commands it
//! issues, the answer that says whether they worked, and the dry run the armed
//! interlock judges a write by.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ados_config::schema;
use ados_config::side_effects;
use ados_control_core::probe::{status_only, PROBE_TIMEOUT};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use serde_norway::{Mapping, Value as Yaml};

use super::write::{merge_document, ConfigWrite};

/// The outcome of a config write, before the unit commands it issued ran.
pub(crate) enum Reply {
    /// Refused, or not stored.
    Refused(Response),
    /// Stored. `failures` names every effect that did not take.
    Stored { body: Value, failures: Vec<String> },
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(response) => response,
            Self::Stored { mut body, failures } => {
                body["applied"] = json!(failures.is_empty());
                if !failures.is_empty() {
                    body["side_effect_failures"] = json!(failures);
                }
                Json(body).into_response()
            }
        }
    }
}

/// The unit commands a blocking write recorded, to run once it is done.
#[derive(Clone, Default)]
pub(super) struct Recorded(Arc<Mutex<Vec<Vec<String>>>>);

impl Recorded {
    pub(super) fn note(&self, program: &str, args: &[&str]) -> bool {
        let mut cmd = vec![program.to_string()];
        cmd.extend(args.iter().map(|a| a.to_string()));
        self.0.lock().unwrap_or_else(|p| p.into_inner()).push(cmd);
        true
    }

    /// Run the recorded commands and add the ones that failed to `reply`. A
    /// restart of this process waits for the answer to leave, so its result
    /// cannot be in it.
    pub(super) async fn run_into(self, mut reply: Reply) -> Reply {
        let commands = std::mem::take(&mut *self.0.lock().unwrap_or_else(|p| p.into_inner()));
        for cmd in commands {
            if restarts_this_process(&cmd) {
                tokio::spawn(async move {
                    tokio::time::sleep(REPLY_GRACE).await;
                    issue(&cmd).await;
                });
                continue;
            }
            if issue(&cmd).await || side_effects::best_effort(&cmd) {
                continue;
            }
            if let Reply::Stored { failures, .. } = &mut reply {
                failures.push(cmd.join(" "));
            }
        }
        reply
    }
}

/// How long a restart of this process waits, so the answer to the write that
/// asked for it reaches the caller first.
const REPLY_GRACE: Duration = Duration::from_millis(200);

const THIS_UNIT: &str = "ados-control.service";

/// Whether a side-effect command restarts the control front itself.
pub(super) fn restarts_this_process(cmd: &[String]) -> bool {
    let label = ados_protocol::launchd::unit_to_label(THIS_UNIT);
    cmd.last().is_some_and(|target| {
        target == THIS_UNIT || target.rsplit_once('/').is_some_and(|(_, job)| job == label)
    })
}

/// Run one side-effect command as a bounded probe; whether it succeeded.
async fn issue(cmd: &[String]) -> bool {
    let Some((program, args)) = cmd.split_first() else {
        return true;
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ok = status_only(program, &args, PROBE_TIMEOUT).await;
    if !ok {
        tracing::warn!(command = %cmd.join(" "), "config side-effect command failed");
    }
    ok
}

/// The two documents as the side effects read them, or `None` when one does
/// not convert to JSON (a non-string YAML key): reading it as empty would
/// remove every marker.
fn as_json(before: Mapping, after: Mapping) -> Option<(Value, Value)> {
    let convert = |m| serde_json::to_value(Yaml::Mapping(m)).ok();
    Some((convert(before)?, convert(after)?))
}

fn etc_dir(config_path: &Path) -> &Path {
    config_path.parent().unwrap_or(Path::new("."))
}

/// Mirror a landed write onto the markers and units. Returns what failed.
pub(super) fn run_side_effects(
    config_path: &Path,
    before: Mapping,
    after: Mapping,
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> Vec<String> {
    let Some((old, new)) = as_json(before, after) else {
        tracing::warn!("config side effects skipped: the document has a non-string key");
        return vec!["config.yaml has a key that is not text, so no service was updated".into()];
    };
    let report = side_effects::apply(&old, &new, etc_dir(config_path), run);
    if !report.failures.is_empty() {
        tracing::warn!(failures = ?report.failures, "config side effects partly failed");
    } else if !report.commands.is_empty() || !report.markers_changed.is_empty() {
        tracing::info!(
            markers = ?report.markers_changed,
            commands = ?report.commands,
            "config side effects applied"
        );
    }
    report.failures
}

/// Whether the `PUT /api/config` body would stop or restart a link-carrying
/// unit. False for a body the route refuses and for one that changes nothing:
/// neither has an effect.
pub(crate) fn drops_a_link(config_path: &Path, body: &Value) -> bool {
    let Ok(write) = serde_json::from_value::<ConfigWrite>(body.clone()) else {
        return false;
    };
    let Ok(document) = schema::read_document(config_path) else {
        return false;
    };
    let before = match serde_norway::to_value(document) {
        Ok(Yaml::Mapping(m)) => m,
        _ => Mapping::new(),
    };
    let mut after = before.clone();
    if !merge_document(config_path, &write, &mut after) || after == before {
        return false;
    }
    as_json(before, after).is_some_and(|(old, new)| {
        !side_effects::links_dropped(&old, &new, etc_dir(config_path)).is_empty()
    })
}

#[cfg(test)]
mod tests;
