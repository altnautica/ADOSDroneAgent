//! The plugin MCP-tool invocation route:
//! `POST /api/plugins/{plugin_id}/tools/{tool}/invoke`.
//!
//! An MCP client (the `ADOS-MCP` connector) invokes a plugin's declared tool
//! through this native route. It forwards `{arguments, timeout_ms?}` to the
//! plugin host's on-box control socket via [`PluginControlClient::tool_invoke`],
//! which reaches the plugin's LIVE connection, runs the tool, and returns its
//! result.
//!
//! A caller admitted on a scoped MCP token must hold the scope the tool's
//! declared `safety_class` names in the installed manifest (a `flight_action`
//! tool needs the `flight` scope); a tool the manifest does not declare is refused
//! to a token. This is enforced here, at the agent, rather than trusted to the
//! connector, because a token can be presented to the agent directly. The
//! plugin host additionally gates the send on the plugin's own token carrying
//! `mcp.expose`, and the tool's effect is bounded by the plugin's other granted
//! capabilities.
//!
//! On a visor a tool whose declared `safety_class` is a flight action is
//! refused for every caller ([`ados_control_core::vehicle_guard`]).
//!
//! A tool invocation is a control-plane operation, so it is a native
//! `ados-control` route.
//!
//! Auth: a native write route — the LAN edge requires the pairing key when paired
//! (or a verified MCP token, whose scope this route then checks against the
//! tool); an unreachable daemon is a 503, never a silent drop.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ados_plugin_host::manifest::PluginManifest;
use ados_protocol::mcp_token::ScopeClass;

use ados_control_core::mcp::tool_scope_class;

use crate::routes::plugins_lifecycle::{Failure, PluginsState};
use ados_control_core::ipc::plugin_control_client::PluginControlError;
use ados_control_core::ipc::PluginControlClient;
use ados_control_core::routes::error::ApiError;

/// The `POST /api/plugins/{plugin_id}/tools/{tool}/invoke` body. Both fields are
/// optional: `arguments` defaults to an empty object, `timeout_ms` to the plugin
/// host's default.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct InvokeToolBody {
    /// The tool's arguments — a JSON object (a map of named params), matching the
    /// MCP `tools/call` shape. Absent → `{}`. A non-object is rejected (it would
    /// otherwise be silently coerced to `{}` at the runner, losing the arguments).
    #[serde(default)]
    #[schemars(with = "Option<serde_json::Map<String, serde_json::Value>>")]
    pub arguments: Option<rmpv::Value>,
    /// Bound on the wait in milliseconds. Absent → the daemon default.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Map a daemon error string to the closest HTTP status. The daemon returns an
/// envelope `error` (surfaced as `Rpc`) for a not-connected plugin, an ungranted
/// capability, an unknown tool, a timeout, or a handler error; each maps to the
/// status a client expects, and the message carries the detail.
fn status_for_rpc(msg: &str) -> StatusCode {
    if msg.starts_with("plugin_not_running") || msg.starts_with("plugin_disconnected") {
        StatusCode::NOT_FOUND
    } else if msg.starts_with("capability_denied") {
        StatusCode::FORBIDDEN
    } else if msg.starts_with("tool_not_found") {
        StatusCode::NOT_FOUND
    } else if msg.starts_with("tool_timeout") {
        StatusCode::GATEWAY_TIMEOUT
    } else {
        StatusCode::BAD_REQUEST
    }
}

/// The `safety_class` an installed manifest declares for `tool` in its agent
/// half's `contributes.tools`, or `None` when the tool is not declared there.
fn tool_safety_class(manifest: &PluginManifest, tool: &str) -> Option<String> {
    let contributes = manifest.agent.as_ref()?.extra.get("contributes")?;
    let tools = serde_json::to_value(contributes.get("tools")?).ok()?;
    tools.as_array()?.iter().find_map(|t| {
        (t.get("name")?.as_str()? == tool)
            .then(|| t.get("safety_class")?.as_str().map(str::to_string))
            .flatten()
    })
}

/// The scope an MCP token must hold to run `tool`: its declared safety class
/// mapped through [`tool_scope_class`]. `None` when the manifest does not
/// declare the tool or names an unknown class: the tool is not token-reachable.
fn tool_scope(manifest: &PluginManifest, tool: &str) -> Option<ScopeClass> {
    tool_safety_class(manifest, tool).and_then(|class| tool_scope_class(&class))
}

/// A tool's answer, fields in sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PluginToolResult {
    pub plugin_id: String,
    /// What the tool returned, as the plugin shapes it; `null` when it
    /// returned nothing JSON can carry.
    pub result: Value,
    pub tool: String,
}

/// `POST /api/plugins/{plugin_id}/tools/{tool}/invoke` — run a plugin's MCP tool
/// and return its result.
pub async fn invoke_plugin_tool(
    State(state): State<PluginsState>,
    Path((plugin_id, tool)): Path<(String, String)>,
    headers: HeaderMap,
    body: Option<Json<InvokeToolBody>>,
) -> Result<Json<PluginToolResult>, Failure> {
    if plugin_id.trim().is_empty() || tool.trim().is_empty() {
        return Err(ApiError::detail(
            StatusCode::BAD_REQUEST,
            "plugin_id and tool must be non-empty",
        )
        .into());
    }
    // A visor's flight controller is a sensor hub: a tool declared as a flight
    // action is refused there whoever the caller is.
    if ados_control_core::vehicle_guard::node_is_visor(&state.app)
        && state
            .plugins
            .installed_manifest(plugin_id.clone())
            .await
            .is_some_and(|m| tool_scope(&m, &tool) == Some(ScopeClass::Flight))
    {
        tracing::warn!(plugin_id = %plugin_id, tool = %tool, "visor_flight_tool_refused");
        return Err(ados_control_core::vehicle_guard::not_a_vehicle_refusal().into());
    }
    // The edge stamps the granted scopes only on a request it admitted on an
    // MCP token (any client-sent value is stripped first). Absent, the caller
    // holds the pairing key or is on-box, and reaches every class.
    if let Some(granted) = headers.get(ados_control_core::mcp::MCP_SCOPES_HEADER) {
        let granted: Vec<String> = granted
            .to_str()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_string)
            .collect();
        let required = state
            .plugins
            .installed_manifest(plugin_id.clone())
            .await
            .and_then(|m| tool_scope(&m, &tool));
        let allowed = required
            .is_some_and(|class| ados_protocol::mcp_token::scope_allows_class(class, &granted));
        if !allowed {
            tracing::warn!(plugin_id = %plugin_id, tool = %tool, "plugin_tool_mcp_scope_denied");
            return Err(ApiError::detail(
                StatusCode::FORBIDDEN,
                "The presented MCP token's scope does not cover this tool's declared safety class.",
            )
            .into());
        }
    }
    let Json(body) = body.unwrap_or_default();
    let arguments = match body.arguments {
        None => rmpv::Value::Map(vec![]),
        Some(v) if matches!(v, rmpv::Value::Map(_)) => v,
        // A scalar/array would be coerced to `{}` at the runner (silent arg loss),
        // so reject it with a clear error rather than run the tool with no args.
        Some(_) => {
            return Err(ApiError::detail(
                StatusCode::BAD_REQUEST,
                "arguments must be a JSON object",
            )
            .into());
        }
    };
    let client = PluginControlClient::default_socket();
    let result = client
        .tool_invoke(&plugin_id, &tool, arguments, body.timeout_ms)
        .await
        .map_err(|e| match e {
            PluginControlError::Rpc(msg) => ApiError::detail(status_for_rpc(&msg), msg),
            PluginControlError::Timeout => ApiError::detail(
                StatusCode::GATEWAY_TIMEOUT,
                "plugin host did not answer in time",
            ),
            e => ApiError::detail(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("plugin host unavailable: {e}"),
            ),
        })?;
    // Round-trip the msgpack result back out as JSON. A non-serializable result
    // degrades to null rather than failing the route.
    let result = serde_json::to_value(&result).unwrap_or(Value::Null);
    Ok(Json(PluginToolResult {
        plugin_id,
        result,
        tool,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> PluginManifest {
        PluginManifest::from_yaml_text(
            "id: com.example.pod\nversion: 1.0.0\ncompatibility:\n  ados_version: \">=0.1.0\"\nagent:\n  entrypoint: agent/py/x.py\n  contributes:\n    tools:\n      - name: fire\n        safety_class: flight_action\n      - name: goto\n        safety_class: flight_action\n      - name: status\n        safety_class: read\n      - name: tune\n        safety_class: admin\n",
        )
        .unwrap()
    }

    /// The typed answer serializes byte for byte as the `json!` body the route
    /// built before.
    #[test]
    fn the_typed_answer_matches_the_untyped_body() {
        let typed = PluginToolResult {
            plugin_id: "com.example.pod".into(),
            result: serde_json::json!({"z": 1, "a": [true, null]}),
            tool: "status".into(),
        };
        let untyped = serde_json::json!({
            "plugin_id": "com.example.pod",
            "tool": "status",
            "result": {"z": 1, "a": [true, null]},
        });
        assert_eq!(
            serde_json::to_string(&typed).unwrap(),
            serde_json::to_string(&untyped).unwrap()
        );
    }

    #[test]
    fn a_tool_needs_the_scope_its_declared_safety_class_names() {
        let m = manifest();
        assert_eq!(
            tool_safety_class(&m, "fire").as_deref(),
            Some("flight_action")
        );
        assert_eq!(tool_safety_class(&m, "status").as_deref(), Some("read"));
        assert_eq!(tool_safety_class(&m, "absent"), None);
        assert_eq!(tool_scope(&m, "tune"), Some(ScopeClass::Admin));
        assert_eq!(tool_scope(&m, "absent"), None);
    }

    #[test]
    fn a_plugin_tool_declared_flight_is_a_flight_action() {
        let m = manifest();
        for (tool, flight) in [
            ("fire", true),
            ("goto", true),
            ("status", false),
            ("tune", false),
            ("absent", false),
        ] {
            assert_eq!(
                tool_scope(&m, tool) == Some(ScopeClass::Flight),
                flight,
                "{tool}"
            );
        }
    }
}
