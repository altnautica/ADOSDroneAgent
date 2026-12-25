//! `GET /api/config` and `PUT /api/config`: the agent config, read and written
//! natively.
//!
//! The config model is described by the committed JSON Schema
//! ([`ados_config::schema`], also served at `/api/config/schema`). That schema
//! carries every field's default, which makes it enough to answer both routes
//! without the model itself:
//!
//! * **Read.** The effective config (defaults overlaid with the on-disk
//!   `config.yaml`, unknown keys ignored, as the model ignores them), plus
//!   `agent.board_override` from the board-override file beside the config.
//!   Every `x-secret` field that holds a value is replaced with `***`.
//! * **Write.** One dotted key (`{key, value}`) or several (`{changes: [{key,
//!   value}]}`), judged whole before one write. A key must name a field in the
//!   schema; a string value is coerced to the field's current type (text callers
//!   can only send strings); the result is validated against the field's schema
//!   (type, enum, bounds), then the whole resulting config against the model's
//!   cross-field rules (`CROSS_FIELD`), and merged into `config.yaml` through
//!   the shared config store, which preserves every other key and the file's
//!   0600 mode. A write that landed then runs the config side effects (enable
//!   markers, unit kicks; [`ados_config::side_effects`]); the answer's `applied`
//!   says whether they all took, and `side_effect_failures` names the ones that
//!   did not. The armed interlock dry-runs the same effects first
//!   ([`drops_a_link`]).
//! * **Fleet address.** `video.wfb.fleet_id` / `fleet_slot` (where the ground
//!   station's slot reconciler delivers the address its registry holds: the
//!   slot with a `fleet_id` beside it in the body, the two applied as one)
//!   are judged by the radio's fleet-identity rule for this profile, written
//!   as a pair the way a bind writes them, and a radio restart onto the new
//!   address is recorded and performed once the vehicle is disarmed
//!   ([`crate::routes::radio_fleet_apply`]); the answer then carries
//!   `radio_restart: "pending"`.
//!
//! Response shapes: the write answers `{status: "ok", key, value, persisted:
//! true, applied: true}`, or `applied: false` with `side_effect_failures:
//! [text]` when the value was stored but a marker or unit command failed (still
//! a 200: the write landed), or a 500 `{status: "error", key, value, persisted: false,
//! persist_error}` when the file write failed, a key the model does not have is
//! a 200 `{"error": "Key not found: <key>"}`, a string that does not coerce is a
//! 200 `{"error": "Invalid value: …"}`, a value the field rejects is a 422
//! `E_VALIDATION`, a value that breaks a cross-field rule is a 422 `{"error":
//! "E_INVALID", "field", "message"}`, a write of `swarm.mode` to a mode that
//! `swarm.experimental_motion` locks is a 422 `{"error": "swarm_motion_locked",
//! "field", "message"}`, and writing the `***` sentinel to a
//! secret is a 400 `E_REDACTED_SENTINEL`. A `changes` write answers `{status:
//! "ok", changes: [{key, value}], persisted: true, applied}`; one refused entry refuses
//! all of it with a 4xx that names the entry, and nothing is written.

use std::path::Path;
use std::sync::LazyLock;

use ados_config::schema::{self, properties};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use ados_control_core::routes::detail;
use ados_control_core::state::AppState;

mod effects;
mod fleet;
mod write;
pub(crate) use effects::drops_a_link;
pub use write::put_config;
#[cfg(test)]
pub(crate) use write::{put_changes_at, put_config_at, ConfigChange, ConfigUpdate};

/// What a secret reads as when it holds a value.
const REDACTED_SENTINEL: &str = "***";

/// The file the HAL detector reads a forced board slug from, beside the config.
const BOARD_OVERRIDE_FILE: &str = "board_override";

/// Every `x-secret` field, as its dotted path split into keys.
static SECRET_PATHS: LazyLock<Vec<Vec<String>>> = LazyLock::new(|| {
    let mut out = Vec::new();
    collect_secrets(schema::parsed(), &mut Vec::new(), &mut out);
    out
});

fn collect_secrets(node: &Value, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    let Some(props) = properties(node) else {
        return;
    };
    for (key, prop) in props {
        path.push(key.clone());
        if prop.get("x-secret") == Some(&Value::Bool(true)) {
            out.push(path.clone());
        } else {
            collect_secrets(prop, path, out);
        }
        path.pop();
    }
}

// ---------------------------------------------------------------------------
// Cross-field rules.
// ---------------------------------------------------------------------------

/// A rule over the whole effective config that no single field's schema can
/// state.
pub(crate) struct CrossRule {
    /// The dotted field a refusal names.
    pub field: &'static str,
    pub message: &'static str,
    /// True when `config` breaks the rule.
    pub violated: fn(&Value) -> bool,
}

/// The config model's cross-field validators, one row per rejecting
/// `model_validator`. A config that breaks one fails to load in every Python
/// unit, so the native write refuses it the same way.
pub(crate) const CROSS_FIELD: &[CrossRule] = &[
    CrossRule {
        field: "battery.critical_cell_mv",
        message: "battery.critical_cell_mv must be less than battery.low_cell_mv",
        violated: battery_critical_not_below_low,
    },
    CrossRule {
        field: "swarm.separation.hard_m",
        message: "swarm.separation.hard_m must be less than swarm.separation.radius_m",
        violated: separation_hard_not_below_radius,
    },
];

/// A write-time rule, not a model rule: a drone has no pilot-in-command arbiter
/// (it runs on a ground station), so arbitration there would refuse every
/// plugin command. Only a write that introduces it is refused, so an existing
/// file still loads and other keys stay writable.
pub(crate) static INJECTOR_ARBITRATION_ON_DRONE: CrossRule = CrossRule {
    field: "mavlink.injector_arbitration",
    message:
        "injector arbitration needs the pilot-in-command arbiter, which runs on a ground station",
    violated: arbitration_on_drone,
};

fn int_at(config: &Value, pointer: &str) -> Option<i64> {
    config.pointer(pointer).and_then(Value::as_i64)
}

fn battery_critical_not_below_low(c: &Value) -> bool {
    let critical = int_at(c, "/battery/critical_cell_mv");
    let low = int_at(c, "/battery/low_cell_mv");
    matches!((critical, low), (Some(crit), Some(low)) if crit >= low)
}

fn separation_hard_not_below_radius(c: &Value) -> bool {
    let hard = int_at(c, "/swarm/separation/hard_m");
    let radius = int_at(c, "/swarm/separation/radius_m");
    matches!((hard, radius), (Some(hard), Some(radius)) if hard >= radius)
}

/// The code a refused swarm motion mode answers with.
const SWARM_MOTION_LOCKED: &str = "swarm_motion_locked";

/// Whether the config names a swarm mode that moves the vehicle by its
/// neighbours without `swarm.experimental_motion`. The swarm layer holds
/// instead, so a write of such a mode is refused rather than stored unflown.
fn swarm_motion_locked(c: &Value) -> bool {
    let mode = c.pointer("/swarm/mode").and_then(Value::as_str);
    matches!(mode, Some("flocking" | "formation"))
        && c.pointer("/swarm/experimental_motion") != Some(&Value::Bool(true))
}

fn arbitration_on_drone(c: &Value) -> bool {
    c.pointer("/agent/profile").and_then(Value::as_str) == Some("drone")
        && c.pointer("/mavlink/injector_arbitration") == Some(&Value::Bool(true))
}

/// The rule a write from `current` to `candidate` breaks, if any.
fn refused_by(current: &Value, candidate: &Value) -> Option<&'static CrossRule> {
    if let Some(rule) = CROSS_FIELD.iter().find(|r| (r.violated)(candidate)) {
        return Some(rule);
    }
    let rule = &INJECTOR_ARBITRATION_ON_DRONE;
    ((rule.violated)(candidate) && !(rule.violated)(current)).then_some(rule)
}

// ---------------------------------------------------------------------------
// GET /api/config
// ---------------------------------------------------------------------------

/// Replace every secret that holds a value with the sentinel. An unset secret
/// stays as it is, so the read still says whether one is set.
fn redact(config: &mut Value) {
    for path in SECRET_PATHS.iter() {
        let Some((leaf, parents)) = path.split_last() else {
            continue;
        };
        let parent = parents.iter().try_fold(&mut *config, |n, k| n.get_mut(k));
        if let Some(value) = parent.and_then(|p| p.get_mut(leaf)) {
            if truthy(value) {
                *value = json!(REDACTED_SENTINEL);
            }
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The forced board slug, or `""` for auto-detect.
fn board_override(config_path: &Path) -> String {
    config_path
        .parent()
        .map(|dir| dir.join(BOARD_OVERRIDE_FILE))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// `GET /api/config` → the effective config, secrets redacted.
pub async fn get_config(State(state): State<AppState>) -> Response {
    let path = state.pairing_paths.config.clone();
    match tokio::task::spawn_blocking(move || read_config_at(&path)).await {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(e)) => detail(StatusCode::SERVICE_UNAVAILABLE, e),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn read_config_at(config_path: &Path) -> Result<Value, String> {
    let mut config = schema::effective(config_path)?;
    if let Some(agent) = config.get_mut("agent").and_then(Value::as_object_mut) {
        agent.insert(
            "board_override".to_string(),
            json!(board_override(config_path)),
        );
    }
    redact(&mut config);
    Ok(config)
}

#[cfg(test)]
mod tests;
