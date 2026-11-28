//! The plugin surface: lifecycle, per-drone config, published state, MCP tools
//! and the passthrough to a plugin's own HTTP API.

use ados_control_core::state::AppState;
use axum::extract::FromRef;

use crate::routes::plugins_lifecycle::PluginsState;
use crate::routes::{
    plugins_config, plugins_lifecycle, plugins_proxy, plugins_state, plugins_tools,
};
use ados_control_core::routes::table::Routes;

pub fn register<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
    PluginsState: FromRef<S>,
{
    // Per-drone config: the GET reads the live store back so a reloaded GCS
    // can hand the plugin's UI its current settings; the PUT flips `active` or
    // settings in the live plugin host. 503 when the plugin host is not up.
    r.get_typed(
        "/api/plugins/{plugin_id}/config",
        plugins_config::get_plugin_config,
    )
    .put_typed(
        "/api/plugins/{plugin_id}/config",
        plugins_config::put_plugin_config,
    )
    // An MCP client runs a plugin's declared tool through the plugin host.
    .post_typed(
        "/api/plugins/{plugin_id}/tools/{tool}/invoke",
        plugins_tools::invoke_plugin_tool,
    )
    // A plugin's latest published state per topic, from its state sidecar.
    .get_typed(
        "/api/plugins/{plugin_id}/state",
        plugins_state::get_plugin_state,
    )
    // The lifecycle: catalog, list and detail, the GCS asset, manifest,
    // attestation and readiness reads, parse and install (upload, URL,
    // built-in), grant, revoke, enable, disable, remove, the update
    // preferences, the capability token and the install-job progress stream.
    // The two upload routes take an archive-sized body; the handler still caps
    // the file.
    .get_typed("/api/v1/plugins/catalog", plugins_lifecycle::get_catalog)
    .get_typed("/api/plugins", plugins_lifecycle::list_plugins)
    // The extension signer keys this node trusts, so Mission Control verifies
    // GCS-side archives against the same set the plugin host enforces.
    .get_typed("/api/plugins/signers", plugins_lifecycle::list_signers)
    .post_typed_limited(
        "/api/plugins/parse",
        plugins_lifecycle::parse_plugin,
        plugins_lifecycle::UPLOAD_BODY_LIMIT,
    )
    .post_typed_limited(
        "/api/plugins/install",
        plugins_lifecycle::install_plugin,
        plugins_lifecycle::UPLOAD_BODY_LIMIT,
    )
    .post_typed(
        "/api/plugins/parse_from_url",
        plugins_lifecycle::parse_from_url,
    )
    .post_typed(
        "/api/plugins/install_from_url",
        plugins_lifecycle::install_from_url,
    )
    .post_typed(
        "/api/plugins/install_builtin",
        plugins_lifecycle::install_builtin,
    )
    .post_typed(
        "/api/plugins/capability-token",
        plugins_lifecycle::mint_capability_token,
    )
    .ws(
        "/api/plugins/jobs/{job_id}",
        plugins_lifecycle::stream_install_job,
    )
    .get_typed("/api/plugins/{plugin_id}", plugins_lifecycle::get_plugin)
    .delete_typed("/api/plugins/{plugin_id}", plugins_lifecycle::remove_plugin)
    .get_typed(
        "/api/plugins/{plugin_id}/gcs/{*asset_path}",
        plugins_lifecycle::get_gcs_asset,
    )
    .get_typed(
        "/api/plugins/{plugin_id}/locales/{lang}",
        plugins_lifecycle::get_locale,
    )
    .get_typed(
        "/api/plugins/{plugin_id}/manifest",
        plugins_lifecycle::get_manifest,
    )
    .get_typed(
        "/api/plugins/{plugin_id}/attestation",
        plugins_lifecycle::get_attestation,
    )
    .get_typed(
        "/api/plugins/{plugin_id}/readiness",
        plugins_lifecycle::get_readiness,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/grant",
        plugins_lifecycle::grant_permission,
    )
    .delete_typed(
        "/api/plugins/{plugin_id}/perms/{permission_id}",
        plugins_lifecycle::revoke_permission,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/enable",
        plugins_lifecycle::enable_plugin,
    )
    // Resolve and cache the models an installed plugin declares (enable runs
    // the same delivery in process).
    .post_typed(
        "/api/vision/plugin-models/{plugin_id}/deliver",
        plugins_lifecycle::deliver_plugin_models,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/disable",
        plugins_lifecycle::disable_plugin,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/pin",
        plugins_lifecycle::pin_plugin,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/unpin",
        plugins_lifecycle::unpin_plugin,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/auto-update",
        plugins_lifecycle::set_auto_update,
    )
    // A plugin's own HTTP API (`agent.http: true`), every method and a
    // WebSocket upgrade, forwarded to its `plugin-http/<id>/http.sock`.
    .get_typed(
        "/api/plugins/{plugin_id}/x/{*rest}",
        plugins_proxy::plugin_http,
    )
    .post_typed(
        "/api/plugins/{plugin_id}/x/{*rest}",
        plugins_proxy::plugin_http,
    )
    .put_typed(
        "/api/plugins/{plugin_id}/x/{*rest}",
        plugins_proxy::plugin_http,
    )
    .patch_typed(
        "/api/plugins/{plugin_id}/x/{*rest}",
        plugins_proxy::plugin_http,
    )
    .delete_typed(
        "/api/plugins/{plugin_id}/x/{*rest}",
        plugins_proxy::plugin_http,
    )
}

/// The plugin routes alone over `state`, for the route tests: no front
/// layers (the armed and visor interlocks, the fallback) wrap them.
#[cfg(test)]
pub(crate) fn test_router(state: PluginsState) -> axum::Router {
    register(Routes::new()).into_parts().0.with_state(state)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// The routes whose answer is not a body this front shapes: the plugin's
    /// own published state, its files (GCS asset, locale bundle, manifest
    /// YAML) and its own HTTP API.
    const OPEN: &[&str] = &[
        "/api/plugins/{plugin_id}/state",
        "/api/plugins/{plugin_id}/gcs/{*asset_path}",
        "/api/plugins/{plugin_id}/locales/{lang}",
        "/api/plugins/{plugin_id}/manifest",
        "/api/plugins/{plugin_id}/x/{*rest}",
    ];

    /// Every plugin route declares the type it answers with, except the
    /// passthroughs, and no two answer types share a schema name.
    #[test]
    fn every_route_declares_its_answer_but_the_passthroughs() {
        let table = register::<PluginsState>(Routes::new()).into_parts().1;
        let mut schemas = BTreeMap::new();
        for route in table.iter().filter(|r| !r.websocket) {
            let open = OPEN.contains(&route.path);
            match &route.response {
                Some(wire) if !wire.is_open() => {
                    assert!(!open, "{} {} is typed now", route.label(), route.path);
                    let schema = serde_json::to_value(wire.root_schema()).unwrap();
                    if let Some(prev) = schemas.insert(wire.name().into_owned(), schema.clone()) {
                        assert_eq!(prev, schema, "two schemas named {}", wire.name());
                    }
                }
                _ => assert!(open, "{} {} declares no answer", route.label(), route.path),
            }
        }
    }
}
