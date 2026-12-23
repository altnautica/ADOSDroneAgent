//! `PUT /api/config`: one key, or several judged together and written once.

use std::path::Path;
use std::time::Duration;

use ados_config::schema::{self, coerce, validate};
use ados_config::side_effects;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use ados_control_core::config_store::{section_path, update_config};
use ados_control_core::routes::{detail, error};
use ados_control_core::state::AppState;

use super::fleet::{fleet_write, FleetWrite};
use super::{refused_by, REDACTED_SENTINEL, SECRET_PATHS};

/// The `PUT /api/config` body for one key: a dotted key and a scalar value.
///
/// `fleet_id` rides only with `video.wfb.fleet_slot`: the two make one fleet
/// address, judged and written together (how a ground station delivers the
/// address its registry holds for a drone it paired). With any other key it
/// is refused.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ConfigUpdate {
    pub key: String,
    pub value: Value,
    #[serde(default)]
    pub fleet_id: Option<u16>,
}

/// One entry of a `changes` write.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ConfigChange {
    pub key: String,
    pub value: Value,
}

/// The `PUT /api/config` body for several keys: every change is judged before
/// any is written, the cross-field rules on the result of all of them.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ConfigChanges {
    pub changes: Vec<ConfigChange>,
}

/// The `PUT /api/config` body. A body with `changes` is the several-key form;
/// a `key` beside it is ignored.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ConfigWrite {
    Many(ConfigChanges),
    One(ConfigUpdate),
}

/// `PUT /api/config` → `{status, key, value, persisted[, persist_error]}` for
/// one key, `{status, changes, persisted[, persist_error]}` for several.
pub async fn put_config(
    State(state): State<AppState>,
    Json(update): Json<ConfigWrite>,
) -> Response {
    let path = state.pairing_paths.config.clone();
    let run_dir = state.paths.run_dir.clone();
    // The blocking pass writes the file and the markers and records the unit
    // commands; the commands then run here as bounded async probes, so a wedged
    // `systemctl` never holds a reactor or blocking-pool thread.
    let issued: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>> = Default::default();
    let record = std::sync::Arc::clone(&issued);
    let write = move || {
        let run = move |program: &str, args: &[&str]| {
            let mut cmd = vec![program.to_string()];
            cmd.extend(args.iter().map(|a| a.to_string()));
            record.lock().unwrap_or_else(|p| p.into_inner()).push(cmd);
            true
        };
        match &update {
            ConfigWrite::One(one) => put_config_at(&path, &run_dir, one, &run),
            ConfigWrite::Many(many) => put_changes_at(&path, &run_dir, &many.changes, &run),
        }
    };
    let resp = match tokio::task::spawn_blocking(write).await {
        Ok(resp) => resp,
        Err(e) => return detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let commands = std::mem::take(&mut *issued.lock().unwrap_or_else(|p| p.into_inner()));
    for cmd in commands {
        if restarts_this_process(&cmd) {
            tokio::spawn(async move {
                tokio::time::sleep(REPLY_GRACE).await;
                issue(&cmd).await;
            });
        } else {
            issue(&cmd).await;
        }
    }
    resp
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

/// Run one side-effect command as a bounded probe.
async fn issue(cmd: &[String]) {
    let Some((program, args)) = cmd.split_first() else {
        return;
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if !ados_control_core::probe::status_only(
        program,
        &args,
        ados_control_core::probe::PROBE_TIMEOUT,
    )
    .await
    {
        tracing::warn!(command = %cmd.join(" "), "config side-effect command failed");
    }
}

/// Why a change is refused, before anything is written.
enum Refusal {
    /// The value is an object, an array or null.
    NotScalar,
    /// The redaction sentinel written to a secret.
    Sentinel,
    UnknownKey,
    /// A text value that does not read as the field's type.
    Uncoercible(String),
    /// The field's own type, enum or bounds.
    Field(Value),
    /// A rule over the whole config, naming the field it blames.
    Rule {
        field: String,
        message: String,
    },
    /// The config on disk could not be read.
    Unreadable(String),
}

fn invalid(field: &str, message: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": "E_INVALID", "field": field, "message": message })),
    )
        .into_response()
}

impl Refusal {
    /// The answer to a write of the one key `key`.
    fn single(self, key: &str) -> Response {
        match self {
            Self::NotScalar => detail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "value must be a boolean, a number or a string",
            ),
            Self::Sentinel => error::nested(
                StatusCode::BAD_REQUEST,
                json!({
                    "code": "E_REDACTED_SENTINEL",
                    "message": format!(
                        "Refusing to write the redaction sentinel '{REDACTED_SENTINEL}' to secret path '{key}'. Submit the real value or omit this field from the PUT."
                    ),
                }),
            ),
            Self::UnknownKey => {
                Json(json!({ "error": format!("Key not found: {key}") })).into_response()
            }
            Self::Uncoercible(e) => {
                Json(json!({ "error": format!("Invalid value: {e}") })).into_response()
            }
            Self::Field(messages) => error::nested(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "code": "E_VALIDATION", "key": key, "messages": messages }),
            ),
            Self::Rule { field, message } => invalid(&field, &message),
            Self::Unreadable(e) => detail(StatusCode::SERVICE_UNAVAILABLE, e),
        }
    }

    /// The answer when the refused change is one of several: always a 4xx (or
    /// the 503), always naming the entry.
    fn in_batch(self, key: &str) -> Response {
        match self {
            Self::NotScalar => invalid(key, "value must be a boolean, a number or a string"),
            Self::UnknownKey => invalid(key, &format!("Key not found: {key}")),
            Self::Uncoercible(e) => invalid(key, &format!("Invalid value: {e}")),
            other => other.single(key),
        }
    }
}

/// Judge one change against its own field and put it into `next`, returning
/// the value as the field's type.
fn check_field(next: &mut Value, key: &str, value: &Value) -> Result<Value, Refusal> {
    if !matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_)) {
        return Err(Refusal::NotScalar);
    }
    let parts: Vec<&str> = key.split('.').collect();
    let is_secret = SECRET_PATHS.iter().any(|p| p.iter().eq(parts.iter()));
    if is_secret && *value == json!(REDACTED_SENTINEL) {
        return Err(Refusal::Sentinel);
    }
    let leaf = schema::field(parts.iter().copied()).ok_or(Refusal::UnknownKey)?;
    let slot = parts.iter().try_fold(next, |n, k| n.get_mut(*k));
    let current = slot.as_deref().unwrap_or(&Value::Null);
    let candidate = coerce(value, current).map_err(Refusal::Uncoercible)?;
    let value = validate(leaf, &candidate).map_err(|messages| Refusal::Field(json!(messages)))?;
    if let Some(slot) = slot {
        *slot = value.clone();
    }
    Ok(value)
}

/// A write that may go ahead: the values as their fields' types, and the fleet
/// address it carries.
struct Judged {
    values: Vec<Value>,
    fleet: Option<FleetWrite>,
}

/// Judge every change, then the config they make together. An error names the
/// key refused and why.
fn check_all<'a>(
    config_path: &Path,
    changes: &[(&'a str, &Value)],
    fleet_id: Option<u16>,
) -> Result<Judged, (&'a str, Refusal)> {
    let first = changes.first().map_or("", |(key, _)| *key);
    let config = schema::effective(config_path).map_err(|e| (first, Refusal::Unreadable(e)))?;
    let mut next = config.clone();
    let mut values = Vec::with_capacity(changes.len());
    for (key, value) in changes {
        values.push(check_field(&mut next, key, value).map_err(|refusal| (*key, refusal))?);
    }
    if let Some(rule) = refused_by(&config, &next) {
        let (field, message) = (rule.field.to_string(), rule.message.to_string());
        return Err((first, Refusal::Rule { field, message }));
    }
    let mut fleet = None;
    for (key, _) in changes {
        let judged = fleet_write(config_path, key, fleet_id, &config, &next);
        let judged = judged.map_err(|message| {
            let field = key.to_string();
            (*key, Refusal::Rule { field, message })
        })?;
        fleet = judged.or(fleet);
    }
    Ok(Judged { values, fleet })
}

/// Write the judged values once and run the side effects of the whole write.
/// `Ok(true)` when a radio restart onto a new fleet address is now owed.
fn persist(
    config_path: &Path,
    run_dir: &Path,
    changes: &[(&str, &Value)],
    values: &[Value],
    fleet: Option<FleetWrite>,
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> Result<bool, String> {
    let mut entries = Vec::with_capacity(changes.len());
    for ((key, _), value) in changes.iter().zip(values) {
        let yaml = serde_norway::to_value(value).map_err(|e| e.to_string())?;
        entries.push((*key, yaml));
    }
    let write = update_config(config_path, |root| {
        let before = root.clone();
        for (key, yaml) in entries {
            let mut parents: Vec<&str> = key.split('.').collect();
            let last = parents.pop().unwrap_or_default();
            section_path(root, &parents)
                .insert(serde_norway::Value::String(last.to_string()), yaml);
        }
        if let Some(f) = fleet {
            // Both halves of the address, as the bind writes them.
            ados_supervisor::bind::keys::apply_fleet_fields(root, f.identity);
        }
        Ok((before, root.clone()))
    })
    .map_err(|e| e.to_string())?;
    if !write.wrote {
        return Ok(false);
    }
    let (before, after) = write.value;
    run_side_effects(config_path, before, after, run);
    let Some(f) = fleet.filter(|f| f.usable) else {
        return Ok(false);
    };
    // The address is on disk; the radio moves onto it when the vehicle is
    // disarmed, and status says so until it has.
    crate::routes::radio_fleet_apply::mark_pending(
        run_dir,
        f.identity.fleet_id,
        f.identity.fleet_slot,
        crate::routes::radio_fleet_apply::radio_unit(f.ground_station),
    );
    Ok(true)
}

/// Finish the answer `body` (what was asked) with how the write went. The route
/// has no live-apply leg, so a value that did not reach the file took no effect
/// at all: that is a server error, not a success.
fn answer(mut body: Value, written: Result<bool, String>) -> Response {
    match written {
        Ok(radio_restart) => {
            body["status"] = json!("ok");
            body["persisted"] = json!(true);
            if radio_restart {
                body["radio_restart"] = json!("pending");
            }
            Json(body).into_response()
        }
        Err(e) => {
            tracing::warn!(error = %e, "config write failed");
            body["status"] = json!("error");
            body["persisted"] = json!(false);
            body["persist_error"] = json!(e);
            (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
        }
    }
}

/// The one-key write. `run` issues the side-effect commands; the enable markers
/// live beside the config. A fleet-address write records the radio restart it
/// owes under `run_dir` ([`crate::routes::radio_fleet_apply`]).
pub(crate) fn put_config_at(
    config_path: &Path,
    run_dir: &Path,
    update: &ConfigUpdate,
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> Response {
    let key = update.key.as_str();
    let changes = [(key, &update.value)];
    let Judged { values, fleet } = match check_all(config_path, &changes, update.fleet_id) {
        Ok(checked) => checked,
        Err((key, refusal)) => return refusal.single(key),
    };
    let written = persist(config_path, run_dir, &changes, &values, fleet, run);
    let mut body = json!({ "key": key, "value": values[0] });
    if let (Some(fleet_id), Ok(_)) = (update.fleet_id, &written) {
        body["fleet_id"] = json!(fleet_id);
    }
    answer(body, written)
}

/// The several-key write: all of it or none.
pub(crate) fn put_changes_at(
    config_path: &Path,
    run_dir: &Path,
    changes: &[ConfigChange],
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> Response {
    if changes.is_empty() {
        return invalid("changes", "changes must name at least one key");
    }
    let pairs: Vec<(&str, &Value)> = changes.iter().map(|c| (c.key.as_str(), &c.value)).collect();
    if let Some((_, (key, _))) = pairs
        .iter()
        .enumerate()
        .find(|(i, (key, _))| pairs[..*i].iter().any(|(seen, _)| seen == key))
    {
        return invalid(key, &format!("{key} is listed twice"));
    }
    let Judged { values, fleet } = match check_all(config_path, &pairs, None) {
        Ok(checked) => checked,
        Err((key, refusal)) => return refusal.in_batch(key),
    };
    let written = persist(config_path, run_dir, &pairs, &values, fleet, run);
    let wrote: Vec<Value> = pairs
        .iter()
        .zip(values)
        .map(|((key, _), value)| json!({ "key": key, "value": value }))
        .collect();
    answer(json!({ "changes": wrote }), written)
}

/// Mirror a landed write onto the markers and units. A document that does not
/// convert to JSON (a non-string YAML key) is skipped rather than read as
/// empty, which would remove every marker.
fn run_side_effects(
    config_path: &Path,
    before: serde_norway::Mapping,
    after: serde_norway::Mapping,
    run: &dyn Fn(&str, &[&str]) -> bool,
) {
    let as_json = |m| serde_json::to_value(serde_norway::Value::Mapping(m));
    let (Ok(old), Ok(new)) = (as_json(before), as_json(after)) else {
        tracing::warn!("config side effects skipped: the document has a non-string key");
        return;
    };
    let etc_dir = config_path.parent().unwrap_or(Path::new("."));
    let report = side_effects::apply(&old, &new, etc_dir, run);
    if !report.failures.is_empty() {
        tracing::warn!(failures = ?report.failures, "config side effects partly failed");
    } else if !report.commands.is_empty() || !report.markers_changed.is_empty() {
        tracing::info!(
            markers = ?report.markers_changed,
            commands = ?report.commands,
            "config side effects applied"
        );
    }
}
