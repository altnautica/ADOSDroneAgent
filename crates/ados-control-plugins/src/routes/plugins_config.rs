//! The plugin per-drone config routes: `PUT` and `GET /api/plugins/{plugin_id}/config`.
//!
//! A GCS skill toggle (the Fly Mode Skill Bar flipping a behavior's `active`
//! flag) and a per-drone settings change (a follow distance/height edit) both
//! write a plugin's per-drone config. The plugin reads that config each tick
//! from the LIVE in-memory store in the running `ados-plugin-host`, so the
//! write must reach that daemon — a disk write alone is not seen until restart.
//! This route is that reach: it forwards `{key, value, scope?}` to the daemon's
//! on-box control socket via [`PluginControlClient`].
//!
//! The write is a native `ados-control` route: config writes are a
//! control-plane operation.
//!
//! The `GET` reads the same live store back (global keys with this drone's own
//! keys over them, exactly what the plugin reads), so the GCS can hand a
//! plugin's UI its current settings after a reload.
//!
//! Auth: this is a write, so it sits in the native route set and the LAN edge
//! requires the pairing key when paired (the same posture as `/api/command` and
//! `/api/vision/designate`); an unreachable daemon is a 503, never a silent drop.

use axum::extract::Path;
use axum::http::StatusCode;
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ados_control_core::ipc::plugin_control_client::PluginControlError;
use ados_control_core::ipc::PluginControlClient;
use ados_control_core::routes::error::ApiError;

/// The `PUT /api/plugins/{plugin_id}/config` body. `value` is any JSON value
/// (a bool for a skill toggle, a number for a follow distance), deserialized
/// straight into an `rmpv::Value` so it round-trips to the daemon losslessly.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PutConfigBody {
    /// The config key to write (e.g. `active`, `follow_distance_m`).
    pub key: String,
    /// The new value. Any JSON scalar/array/object.
    #[schemars(with = "serde_json::Value")]
    pub value: rmpv::Value,
    /// `drone` (per-drone, the default) or `global`. Absent/empty → drone.
    #[serde(default)]
    pub scope: Option<String>,
}

/// Pull the effective scope string out of the daemon's `{set, scope}` response.
fn scope_of(args: &rmpv::Value) -> Option<String> {
    match args {
        rmpv::Value::Map(m) => m
            .iter()
            .find(|(k, _)| k.as_str() == Some("scope"))
            .and_then(|(_, v)| v.as_str())
            .map(|s| s.to_string()),
        _ => None,
    }
}

/// The `{"detail"}` error for a failed config exchange with the plugin host:
/// a request the daemon rejected (empty key, bad scope) is a 400, a daemon
/// that did not answer in time a 504, an unreachable daemon (plugin host not
/// up) a 503. A config write is never silently dropped.
fn host_error(e: PluginControlError) -> ApiError {
    match e {
        PluginControlError::Rpc(msg) => ApiError::detail(StatusCode::BAD_REQUEST, msg),
        PluginControlError::Timeout => ApiError::detail(
            StatusCode::GATEWAY_TIMEOUT,
            "plugin host did not answer in time",
        ),
        e => ApiError::detail(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("plugin host unavailable: {e}"),
        ),
    }
}

/// The config write the plugin host applied, fields in sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PluginConfigSet {
    pub key: String,
    pub plugin_id: String,
    /// The scope the host wrote (`drone` or `global`); `null` when it named
    /// none.
    pub scope: Option<String>,
    pub set: bool,
}

/// `PUT /api/plugins/{plugin_id}/config` — write a plugin's per-drone config to
/// the live plugin host.
pub async fn put_plugin_config(
    Path(plugin_id): Path<String>,
    Json(body): Json<PutConfigBody>,
) -> Result<Json<PluginConfigSet>, ApiError> {
    if body.key.trim().is_empty() {
        return Err(ApiError::detail(
            StatusCode::BAD_REQUEST,
            "key must be a non-empty string",
        ));
    }
    let client = PluginControlClient::default_socket();
    let resp = client
        .config_set(&plugin_id, &body.key, body.value, body.scope.as_deref())
        .await
        .map_err(host_error)?;
    Ok(Json(PluginConfigSet {
        key: body.key,
        plugin_id,
        scope: scope_of(&resp),
        set: true,
    }))
}

/// A plugin's effective per-drone config, fields in sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PluginConfig {
    pub plugin_id: String,
    /// The global keys with this drone's own keys over them, exactly what the
    /// plugin reads; the values are the plugin's own.
    #[schemars(with = "serde_json::Map<String, Value>")]
    pub values: Value,
}

/// `GET /api/plugins/{plugin_id}/config` — the plugin's effective per-drone
/// config from the live plugin host, `{plugin_id, values: {key: value}}`.
pub async fn get_plugin_config(
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginConfig>, ApiError> {
    let client = PluginControlClient::default_socket();
    let values = client.config_get(&plugin_id).await.map_err(host_error)?;
    let values =
        serde_json::to_value(&values).unwrap_or_else(|_| Value::Object(Default::default()));
    Ok(Json(PluginConfig { plugin_id, values }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The typed answers serialize byte for byte as the `json!` bodies the
    /// routes built before (sorted keys, `null` scope kept).
    #[test]
    fn the_typed_answers_match_the_untyped_bodies() {
        let set = PluginConfigSet {
            key: "active".into(),
            plugin_id: "com.example.follow".into(),
            scope: None,
            set: true,
        };
        let untyped =
            json!({"set": true, "plugin_id": "com.example.follow", "key": "active", "scope": null});
        assert_eq!(
            serde_json::to_string(&set).unwrap(),
            serde_json::to_string(&untyped).unwrap()
        );
        let read = PluginConfig {
            plugin_id: "com.example.follow".into(),
            values: json!({"follow_distance_m": 12.5, "active": true}),
        };
        let untyped = json!({"plugin_id": "com.example.follow", "values": {"follow_distance_m": 12.5, "active": true}});
        assert_eq!(
            serde_json::to_string(&read).unwrap(),
            serde_json::to_string(&untyped).unwrap()
        );
    }
}
