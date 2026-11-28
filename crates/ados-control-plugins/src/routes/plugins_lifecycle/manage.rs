//! The lifecycle writes on an installed plugin: grant, revoke, enable, disable,
//! remove, and the auto-update preferences (pin, unpin, auto-update).

use std::collections::HashMap;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ados_control_core::routes::error::ApiError;

use ados_plugin_host::supervisor::PluginSupervisor;

use super::install::parse_body;
use super::PluginsState;
use super::{query_bool, Failure, Refusal};

/// How long enable waits for a plugin's declared models to resolve (a cache
/// hit is immediate; a first fetch downloads).
const MODEL_DELIVERY_TIMEOUT: Duration = Duration::from_secs(300);

/// Load the state and require `plugin_id` to be installed. A fresh supervisor
/// holds no installs until it reads the state file.
fn require_installed(sup: &mut PluginSupervisor, plugin_id: &str) -> Result<(), Refusal> {
    sup.refresh().map_err(|e| Refusal::host_io(e.to_string()))?;
    if sup.find_install(plugin_id).is_none() {
        return Err(Refusal::not_installed(plugin_id));
    }
    Ok(())
}

/// `{ok: true}`: the lifecycle write was applied.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginOk")]
pub struct OkBody {
    ok: bool,
}

fn ok() -> Json<OkBody> {
    Json(OkBody { ok: true })
}

#[derive(Deserialize)]
struct GrantRequest {
    permission_id: String,
}

/// `POST /api/plugins/{plugin_id}/grant`: `{permission_id}`. A permission the
/// manifest does not declare is `11 permission_deny`.
pub async fn grant_permission(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
    body: Bytes,
) -> Result<Json<OkBody>, Failure> {
    let req: GrantRequest = parse_body(&body)?;
    let result = state
        .plugins
        .write(move |sup| {
            require_installed(sup, &plugin_id)?;
            sup.grant_permission(&plugin_id, &req.permission_id)
                .map_err(|e| {
                    let msg = e.to_string();
                    if msg.contains("did not declare") || msg.contains("not declared") {
                        Refusal::new(11, "permission_deny", msg, StatusCode::BAD_REQUEST)
                    } else {
                        Refusal::from_operation(&e)
                    }
                })
        })
        .await
        .and_then(|r| r);
    result?;
    Ok(ok())
}

/// The permissions still granted after a revoke.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginPermissionRevoked")]
pub struct RevokeResponse {
    ok: bool,
    plugin_id: String,
    granted: Vec<String>,
    requires_restart: bool,
}

/// `DELETE /api/plugins/{plugin_id}/perms/{permission_id}`: revoke, answering
/// the permissions still granted. Takes effect at once (the unit and the
/// plugin's token are refreshed), so no restart is needed.
pub async fn revoke_permission(
    State(state): State<PluginsState>,
    AxumPath((plugin_id, permission_id)): AxumPath<(String, String)>,
) -> Result<Json<RevokeResponse>, Failure> {
    let revoked = state
        .plugins
        .write(move |sup| {
            require_installed(sup, &plugin_id)?;
            sup.revoke_permission(&plugin_id, &permission_id)
                .map_err(|e| Refusal::from_operation(&e))?;
            let granted = sup
                .find_install(&plugin_id)
                .map(|i| {
                    i.permissions
                        .iter()
                        .filter(|(_, g)| g.granted)
                        .map(|(id, _)| id.clone())
                        .collect()
                })
                .unwrap_or_default();
            Ok(RevokeResponse {
                ok: true,
                plugin_id,
                granted,
                requires_restart: false,
            })
        })
        .await
        .and_then(|r| r)?;
    Ok(Json(revoked))
}

/// Resolve and cache the models `plugin_id` declares. The per-model status
/// list when it declares any; `None` when it declares none, the delivery was
/// refused, or it overran [`MODEL_DELIVERY_TIMEOUT`], none of which fails the
/// enable.
async fn deliver_models(state: &PluginsState, plugin_id: &str) -> Option<Value> {
    match tokio::time::timeout(
        MODEL_DELIVERY_TIMEOUT,
        state.plugins.deliver_models(plugin_id),
    )
    .await
    {
        Ok(Ok(models)) if !models.is_empty() => Some(Value::Array(models)),
        Ok(Ok(_)) => None,
        Ok(Err(r)) => {
            tracing::warn!(plugin_id, error = %r.detail, "plugin_model_delivery_refused");
            None
        }
        Err(_) => {
            tracing::warn!(plugin_id, "plugin_model_delivery_timed_out");
            None
        }
    }
}

/// `POST /api/plugins/{plugin_id}/enable`: enable and start. Then, best-effort,
/// the models the plugin declares are delivered and their status recorded on
/// the install, so the plugin finds its model on first call and the GCS sees
/// what is still missing.
pub async fn enable_plugin(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<OkBody>, Failure> {
    let id = plugin_id.clone();
    state
        .plugins
        .write(move |sup| {
            require_installed(sup, &id)?;
            sup.enable(&id).map_err(|e| Refusal::from_operation(&e))
        })
        .await
        .and_then(|r| r)?;
    if let Some(models) = deliver_models(&state, &plugin_id).await {
        let total = models.as_array().map_or(0, Vec::len);
        let id = plugin_id.clone();
        let recorded = state
            .plugins
            .write(move |sup| sup.set_model_status(&id, models))
            .await;
        match recorded {
            Ok(Ok(())) => tracing::info!(plugin_id, total, "plugin_models_delivered"),
            Ok(Err(e)) => tracing::warn!(plugin_id, error = %e, "plugin_model_status_save_failed"),
            Err(r) => {
                tracing::warn!(plugin_id, error = %r.detail, "plugin_model_status_save_failed")
            }
        }
    }
    Ok(ok())
}

/// `POST /api/plugins/{plugin_id}/disable`: stop and disable.
pub async fn disable_plugin(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<OkBody>, Failure> {
    state
        .plugins
        .write(move |sup| {
            require_installed(sup, &plugin_id)?;
            sup.disable(&plugin_id)
                .map_err(|e| Refusal::from_operation(&e))
        })
        .await
        .and_then(|r| r)?;
    Ok(ok())
}

/// `{ok, warning}`: the plugin was removed.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginRemoved")]
pub struct RemoveResponse {
    ok: bool,
    /// Why the manifest could not be read when the install was removed
    /// without it; `null` on a normal remove.
    warning: Option<String>,
}

/// `DELETE /api/plugins/{plugin_id}?keep_data=`: disable, remove the units and
/// files, and (unless `keep_data`) the plugin's logs. `{ok, warning}`.
pub async fn remove_plugin(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<RemoveResponse>, Failure> {
    let keep_data = match query.get("keep_data").map(|v| query_bool(v)) {
        None => false,
        Some(Some(b)) => b,
        Some(None) => {
            return Err(ApiError::detail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "keep_data must be a boolean",
            )
            .into())
        }
    };
    let outcome = state
        .plugins
        .write(move |sup| {
            require_installed(sup, &plugin_id)?;
            sup.remove(&plugin_id, keep_data)
                .map_err(|e| Refusal::from_operation(&e))
        })
        .await
        .and_then(|r| r)?;
    Ok(Json(RemoveResponse {
        ok: true,
        warning: outcome.warning,
    }))
}

/// The version auto-update now holds the plugin at (`null`: unpinned).
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginPin")]
pub struct PinResponse {
    ok: bool,
    plugin_id: String,
    pinned_version: Option<String>,
}

#[derive(Deserialize)]
struct PinRequest {
    version: String,
}

/// Record the version auto-update holds a plugin at (`None` lifts the pin).
async fn write_pin(
    state: &PluginsState,
    plugin_id: String,
    version: Option<String>,
) -> Result<Json<PinResponse>, Failure> {
    let pinned = state
        .plugins
        .write(move |sup| {
            require_installed(sup, &plugin_id)?;
            sup.set_pinned_version(&plugin_id, version.clone())
                .map_err(|e| Refusal::from_operation(&e))?;
            Ok(PinResponse {
                ok: true,
                plugin_id,
                pinned_version: version,
            })
        })
        .await
        .and_then(|r| r)?;
    Ok(Json(pinned))
}

/// `POST /api/plugins/{plugin_id}/pin`: `{version}`. Auto-update keeps the
/// plugin at this version.
pub async fn pin_plugin(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
    body: Bytes,
) -> Result<Json<PinResponse>, Failure> {
    let req: PinRequest = parse_body(&body)?;
    let version = req.version.trim().to_string();
    if version.is_empty() {
        return Err(Refusal::usage("usage_error", "version required").into());
    }
    write_pin(&state, plugin_id, Some(version)).await
}

/// `POST /api/plugins/{plugin_id}/unpin`: lift the pin.
pub async fn unpin_plugin(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<PinResponse>, Failure> {
    write_pin(&state, plugin_id, None).await
}

#[derive(Deserialize)]
struct AutoUpdateRequest {
    enabled: bool,
}

/// Whether the cloud relay's daily check may now update the plugin.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginAutoUpdate")]
pub struct AutoUpdateResponse {
    ok: bool,
    plugin_id: String,
    auto_update: bool,
}

/// `POST /api/plugins/{plugin_id}/auto-update`: `{enabled}`. Whether the
/// cloud relay's daily check may update this plugin.
pub async fn set_auto_update(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
    body: Bytes,
) -> Result<Json<AutoUpdateResponse>, Failure> {
    let req: AutoUpdateRequest = parse_body(&body)?;
    let updated = state
        .plugins
        .write(move |sup| {
            require_installed(sup, &plugin_id)?;
            sup.set_auto_update(&plugin_id, req.enabled)
                .map_err(|e| Refusal::from_operation(&e))?;
            Ok(AutoUpdateResponse {
                ok: true,
                plugin_id,
                auto_update: req.enabled,
            })
        })
        .await
        .and_then(|r| r)?;
    Ok(Json(updated))
}
