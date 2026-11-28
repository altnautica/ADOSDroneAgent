//! The lifecycle reads: the install list and detail, a GCS asset, the installed
//! manifest, the install attestation, service readiness and the bundled catalog.

use std::path::{Component, Path, PathBuf};

use axum::extract::{Path as AxumPath, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::Value;

use ados_plugin_host::attestation::Attestation;
use ados_plugin_host::manifest::{gcs_block_json, PluginManifest};
use ados_plugin_host::services::declared_services;
use ados_plugin_host::supervisor::PluginSupervisor;
use ados_plugin_host::systemd::{log_path_for, service_log_path_for, unit_name_for};

use super::install::enrich_permissions;
use super::PluginsState;
use super::{respond, Failure, Refusal};
use ados_control_core::plugin_sidecar::is_plugin_id;

mod assets;
mod wire;

pub use assets::get_gcs_asset;
use assets::*;
pub use wire::{AttestationDto, Catalog, DetailDto, ListDto, ReadinessDto};
use wire::{InstallDto, ManifestDto, McpDto};

/// The first-party catalog shipped with this build.
const BUNDLED_CATALOG: &str = include_str!("../../../../../src/ados/data/plugin-catalog.json");

/// The bundled catalog, parsed. A catalog that does not parse (a broken build)
/// reads as the empty catalog with the parse error.
pub(crate) fn bundled_catalog() -> Catalog {
    serde_json::from_str(BUNDLED_CATALOG).unwrap_or_else(|e| Catalog {
        error: Some(e.to_string()),
        plugins: Vec::new(),
        schema_version: 1,
        source: "first-party-bundled".to_string(),
    })
}

/// `GET /api/v1/plugins/catalog`: the first-party catalog bundled with the
/// agent, so a fully local install still has a browse surface.
pub async fn get_catalog() -> Json<Catalog> {
    Json(bundled_catalog())
}

/// `GET /api/plugins` → `{installs: [...]}`.
pub async fn list_plugins(State(state): State<PluginsState>) -> Result<Json<ListDto>, Failure> {
    let list = state
        .plugins
        .read(|sup| {
            Ok(ListDto {
                installs: sup.installs().iter().map(InstallDto::from).collect(),
            })
        })
        .await?;
    Ok(Json(list))
}

/// The halves a manifest carries, agent first.
pub(crate) fn halves(manifest: &PluginManifest) -> Vec<&'static str> {
    let mut out = Vec::with_capacity(2);
    if manifest.agent.is_some() {
        out.push("agent");
    }
    if manifest.gcs.is_some() {
        out.push("gcs");
    }
    out
}

/// A free-form top-level string field (`license`, `author`), `""` when absent.
pub(crate) fn top_level_str(manifest: &PluginManifest, key: &str) -> String {
    manifest
        .other
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// The MCP tool/resource/prompt contributions across both halves, each tagged
/// with the half that declares it.
fn mcp_contributions(manifest: &PluginManifest) -> McpDto {
    let mut out = McpDto {
        tools: Vec::new(),
        resources: Vec::new(),
        prompts: Vec::new(),
    };
    let halves = [
        ("agent", manifest.agent.as_ref().map(|a| &a.extra)),
        ("gcs", manifest.gcs.as_ref().map(|g| &g.extra)),
    ];
    for (half, extra) in halves {
        let Some(contributes) = extra.and_then(|e| e.get("contributes")) else {
            continue;
        };
        for (key, list) in [
            ("tools", &mut out.tools),
            ("resources", &mut out.resources),
            ("prompts", &mut out.prompts),
        ] {
            let Some(Value::Array(items)) = contributes
                .get(key)
                .and_then(|v| serde_json::to_value(v).ok())
            else {
                continue;
            };
            for item in items {
                if let Value::Object(mut map) = item {
                    map.insert("half".to_string(), Value::String(half.to_string()));
                    list.push(Value::Object(map));
                }
            }
        }
    }
    out
}

/// The installed manifest, or the refusal the detail routes answer with.
fn installed_manifest(sup: &PluginSupervisor, plugin_id: &str) -> Result<PluginManifest, Refusal> {
    sup.installed_manifest(plugin_id)
        .map_err(|e| Refusal::host_io(e.0))
}

/// `GET /api/plugins/{plugin_id}`: the install record, the granted capability
/// ids, the manifest summary with the GCS block and MCP contributions, and the
/// host-computed unit name and log paths (main and per declared service).
pub async fn get_plugin(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<DetailDto>, Failure> {
    let detail = state
        .plugins
        .read(move |sup| {
            let install = sup
                .find_install(&plugin_id)
                .ok_or_else(|| Refusal::not_installed(&plugin_id))?;
            let manifest = installed_manifest(sup, &plugin_id)?;
            let permission_ids: Vec<String> = manifest.declared_permissions().into_iter().collect();
            let granted_capabilities = install
                .permissions
                .iter()
                .filter(|(_, g)| g.granted)
                .map(|(id, _)| id.clone())
                .collect();
            let log_dir = &sup.paths().log_dir;
            let service_logs = declared_services(&manifest)
                .unwrap_or_default()
                .into_iter()
                .map(|s| {
                    let path = service_log_path_for(log_dir, &plugin_id, &s.name);
                    (s.name, path.to_string_lossy().into_owned())
                })
                .collect();
            Ok(DetailDto {
                install: InstallDto::from(install),
                granted_capabilities,
                manifest: ManifestDto {
                    id: manifest.id.clone(),
                    version: manifest.version.clone(),
                    name: manifest.name.clone(),
                    risk: manifest.risk.clone(),
                    license: top_level_str(&manifest, "license"),
                    halves: halves(&manifest),
                    gcs: gcs_block_json(&manifest),
                    permissions: enrich_permissions(&permission_ids, Some(&manifest), sup),
                    mcp: mcp_contributions(&manifest),
                },
                unit: unit_name_for(&plugin_id),
                log_path: log_path_for(log_dir, &plugin_id)
                    .to_string_lossy()
                    .into_owned(),
                service_logs,
            })
        })
        .await?;
    Ok(Json(detail))
}

/// `GET /api/plugins/{plugin_id}/locales/{lang}`: the installed plugin's
/// `locales/<lang>.json` bundle, so the GCS renders the plugin's declarative
/// strings (parameter groups, labels) in the plugin's own words. `lang` is a
/// bare tag (letters, digits, `-`, `_`); anything else is refused.
pub async fn get_locale(
    State(state): State<PluginsState>,
    AxumPath((plugin_id, lang)): AxumPath<(String, String)>,
) -> Response {
    let result = state
        .plugins
        .read(move |sup| {
            if sup.find_install(&plugin_id).is_none() || !is_plugin_id(&plugin_id) {
                return Err(Refusal::not_installed(&plugin_id));
            }
            let tag_ok = !lang.is_empty()
                && lang.len() <= 16
                && lang
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !tag_ok {
                return Err(Refusal::new(
                    12,
                    "manifest_invalid",
                    "locale tag must be letters, digits, '-' or '_'",
                    StatusCode::BAD_REQUEST,
                ));
            }
            let root = sup.paths().install_dir.join(&plugin_id).join("locales");
            let target = resolve_gcs_asset(&root, &format!("{lang}.json"))?
                .ok_or_else(|| Refusal::not_found(format!("locale {lang:?} not found")))?;
            std::fs::read(&target)
                .map_err(|e| Refusal::host_io(format!("read of locale failed: {e}")))
        })
        .await;
    respond(result.map(|body| {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response()
    }))
}

/// `GET /api/plugins/{plugin_id}/manifest`: the installed `manifest.yaml`
/// byte for byte (refused when it no longer matches the recorded hash), so an
/// inline GCS module can check it against the attestation.
pub async fn get_manifest(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Response {
    let result = state
        .plugins
        .read(move |sup| {
            if sup.find_install(&plugin_id).is_none() {
                return Err(Refusal::not_installed(&plugin_id));
            }
            sup.installed_manifest_bytes(&plugin_id)
                .map_err(|e| Refusal::host_io(e.0))
        })
        .await;
    respond(result.map(|bytes| {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/yaml; charset=utf-8")],
            bytes,
        )
            .into_response()
    }))
}

/// `GET /api/plugins/{plugin_id}/attestation`: `{signature, files: [{path,
/// sha256, payload?}]}`, the archive `SIGNATURE` entry and every attested file's
/// digest (payloads marked), written at install.
pub async fn get_attestation(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<AttestationDto>, Failure> {
    let attestation = state
        .plugins
        .read(move |sup| {
            if sup.find_install(&plugin_id).is_none() || !is_plugin_id(&plugin_id) {
                return Err(Refusal::not_installed(&plugin_id));
            }
            let dir = sup.paths().install_dir.join(&plugin_id);
            if !Attestation::path_in(&dir).exists() {
                return Err(Refusal::not_found(format!(
                    "plugin {plugin_id} has no install attestation; reinstall it"
                )));
            }
            sup.attestation(&plugin_id)
                .map_err(|e| Refusal::host_io(e.0))
        })
        .await?;
    Ok(Json(attestation.into()))
}

/// `GET /api/plugins/{plugin_id}/readiness`: `{ok, plugin_id, services}`, each
/// declared service that runs on this node probed now (empty when none).
pub async fn get_readiness(
    State(state): State<PluginsState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<ReadinessDto>, Failure> {
    let readiness = state
        .plugins
        .read(move |sup| {
            if sup.find_install(&plugin_id).is_none() {
                return Err(Refusal::not_installed(&plugin_id));
            }
            let services = sup
                .service_readiness(&plugin_id)
                .map_err(|e| {
                    if e.0.contains("not installed") {
                        Refusal::not_found(e.0)
                    } else {
                        Refusal::host_io(e.0)
                    }
                })?
                .unwrap_or_else(|| Value::Array(Vec::new()));
            Ok(ReadinessDto {
                ok: true,
                plugin_id,
                services,
            })
        })
        .await?;
    Ok(Json(readiness))
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
