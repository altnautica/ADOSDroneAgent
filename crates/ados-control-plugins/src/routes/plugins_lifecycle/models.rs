//! Model delivery for an installed plugin.
//!
//! `POST /api/vision/plugin-models/{plugin_id}/deliver` resolves and caches the
//! board-appropriate variant of every model the plugin declares: board-match
//! select, then a verified cache hit, else a fetch verified against the pinned
//! sha256, else `needs_model` with a reason. Enable runs the same delivery in
//! process and records the list as the install's `model_status` (the
//! heartbeat and the host's `vision.read_model` read it from there); this route
//! writes no plugin state. The plugin registers the delivered path with the
//! engine itself, through the capability-gated SDK `register_model`.

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use ados_control_core::plugin_sidecar::is_plugin_id;
use ados_plugin_host::manifest::PluginManifest;

use super::{Failure, PluginLifecycle, PluginsState, Refusal};

/// The raw `agent.contributes.vision.models` entries of a manifest.
fn declared_models(manifest: &PluginManifest) -> Vec<Value> {
    manifest
        .agent
        .as_ref()
        .and_then(|a| a.extra.get("contributes"))
        .and_then(|c| c.get("vision"))
        .and_then(|v| v.get("models"))
        .and_then(|m| serde_json::to_value(m).ok())
        .and_then(|m| m.as_array().cloned())
        .unwrap_or_default()
}

impl PluginLifecycle {
    /// Resolve and cache the models `plugin_id` declares, as the per-model
    /// status list (empty when it declares none or no delivery is wired).
    pub(crate) async fn deliver_models(&self, plugin_id: &str) -> Result<Vec<Value>, Refusal> {
        if !is_plugin_id(plugin_id) {
            return Err(Refusal::usage(
                "usage_error",
                format!("invalid plugin id '{plugin_id}'"),
            ));
        }
        let id = plugin_id.to_string();
        let manifest = self
            .read(move |sup| {
                sup.find_install(&id)
                    .ok_or_else(|| Refusal::not_installed(&id))?;
                sup.installed_manifest(&id)
                    .map_err(|e| Refusal::new(12, "manifest_invalid", e.0, StatusCode::BAD_REQUEST))
            })
            .await?;
        let entries = declared_models(&manifest);
        let Some(delivery) = self.model_delivery.as_ref().filter(|_| !entries.is_empty()) else {
            return Ok(Vec::new());
        };
        let models = delivery(entries).await;
        let needs_model = models
            .iter()
            .filter(|m| m.get("state").and_then(Value::as_str) != Some("resolved"))
            .count();
        tracing::info!(
            plugin_id,
            total = models.len(),
            needs_model,
            "plugin_models_delivered"
        );
        Ok(models)
    }
}

/// The delivery answer, fields in sorted-key order.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginModelsDelivered")]
pub struct DeliveredDto {
    /// Each declared model's resolution, as the vision model cache reports
    /// it.
    models: Vec<Value>,
    ok: bool,
    plugin_id: String,
}

/// `POST /api/vision/plugin-models/{plugin_id}/deliver`.
pub async fn deliver_plugin_models(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<DeliveredDto>, Failure> {
    let models = state.plugins.deliver_models(&plugin_id).await?;
    Ok(Json(DeliveredDto {
        models,
        ok: true,
        plugin_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The typed answer serializes byte for byte as the `json!` body the route
    /// built before (sorted keys).
    #[test]
    fn the_typed_answer_matches_the_untyped_body() {
        let models = vec![serde_json::json!({"state": "resolved", "id": "yolo"})];
        let typed = DeliveredDto {
            models: models.clone(),
            ok: true,
            plugin_id: "com.example.follow".into(),
        };
        let untyped =
            serde_json::json!({"ok": true, "plugin_id": "com.example.follow", "models": models});
        assert_eq!(
            serde_json::to_string(&typed).unwrap(),
            serde_json::to_string(&untyped).unwrap()
        );
    }
}
