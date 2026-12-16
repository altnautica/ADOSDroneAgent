//! The lifecycle reads' answer types: the bundled catalog, the install list and
//! detail, the install attestation and service readiness.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ados_plugin_host::attestation::{Attestation, AttestedFile};
use ados_plugin_host::state::{PluginInstall, PluginSource, PluginStatus};

use super::super::install::PermissionDto;

/// The bundled first-party catalog (`scripts/sync-plugin-catalog.py` writes
/// it). Fields are in sorted-key order, the order the file's keys are served
/// in; an unknown key fails the parse rather than vanish from the answer.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "PluginCatalog")]
pub struct Catalog {
    /// Why the bundled catalog did not parse (a broken build); absent when it
    /// did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    pub(crate) plugins: Vec<CatalogEntry>,
    pub(crate) schema_version: u32,
    pub(crate) source: String,
}

/// One catalog entry: a published extension release, pinned by its sha256.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "PluginCatalogEntry")]
pub struct CatalogEntry {
    pub(crate) archive_sha256: String,
    pub(crate) author: String,
    pub(crate) category: String,
    pub(crate) description: String,
    pub(crate) download_url: String,
    /// `agent` and/or `gcs`.
    pub(crate) halves: Vec<String>,
    pub(crate) homepage: String,
    pub(crate) id: String,
    pub(crate) license: String,
    pub(crate) name: String,
    pub(crate) risk: String,
    pub(crate) version: String,
}

/// One permission grant on the wire.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginGrant")]
struct GrantDto {
    granted: bool,
    granted_at: Option<i64>,
}

/// Where an installed plugin came from, as the plugin state names it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "PluginSource")]
enum SourceDto {
    LocalFile,
    GitUrl,
    Registry,
}

impl From<PluginSource> for SourceDto {
    fn from(source: PluginSource) -> Self {
        match source {
            PluginSource::LocalFile => Self::LocalFile,
            PluginSource::GitUrl => Self::GitUrl,
            PluginSource::Registry => Self::Registry,
        }
    }
}

/// An installed plugin's lifecycle status, as the plugin state names it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(rename = "PluginStatus")]
enum StatusDto {
    Installed,
    Enabled,
    Running,
    Disabled,
    Failed,
    Incompatible,
}

impl From<PluginStatus> for StatusDto {
    fn from(status: PluginStatus) -> Self {
        match status {
            PluginStatus::Installed => Self::Installed,
            PluginStatus::Enabled => Self::Enabled,
            PluginStatus::Running => Self::Running,
            PluginStatus::Disabled => Self::Disabled,
            PluginStatus::Failed => Self::Failed,
            PluginStatus::Incompatible => Self::Incompatible,
        }
    }
}

/// One install record on the wire, in the field order clients parse.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginInstallRecord")]
pub(crate) struct InstallDto {
    plugin_id: String,
    version: String,
    source: SourceDto,
    source_uri: Option<String>,
    signer_id: Option<String>,
    manifest_hash: String,
    status: StatusDto,
    installed_at: i64,
    enabled_at: Option<i64>,
    /// Why the host stopped or refused the plugin (`tampered: <detail>`,
    /// `signer_revoked`, ...), `null` when it has not failed.
    failure_reason: Option<String>,
    permissions: BTreeMap<String, GrantDto>,
    revocation_pending: bool,
    /// A newer registry version this install has not taken (one the operator
    /// must approve, or any newer version of a pinned install or one with
    /// auto-update off); `null` when it is current or unchecked.
    update_available: Option<UpdateAvailableDto>,
}

/// A newer version the registry publishes for an install.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginUpdateAvailable")]
pub(crate) struct UpdateAvailableDto {
    version: String,
}

impl From<&PluginInstall> for InstallDto {
    fn from(install: &PluginInstall) -> Self {
        Self {
            plugin_id: install.plugin_id.clone(),
            version: install.version.clone(),
            source: install.source.into(),
            source_uri: install.source_uri.clone(),
            signer_id: install.signer_id.clone(),
            manifest_hash: install.manifest_hash.clone(),
            status: install.status.into(),
            installed_at: install.installed_at,
            enabled_at: install.enabled_at,
            failure_reason: install.failure_reason.clone(),
            permissions: install
                .permissions
                .iter()
                .map(|(id, g)| {
                    (
                        id.clone(),
                        GrantDto {
                            granted: g.granted,
                            granted_at: g.granted_at,
                        },
                    )
                })
                .collect(),
            revocation_pending: install.revocation_pending,
            update_available: install
                .update_available
                .as_ref()
                .map(|u| UpdateAvailableDto {
                    version: u.version.clone(),
                }),
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginList")]
pub struct ListDto {
    pub(super) installs: Vec<InstallDto>,
}

/// The MCP contributions a manifest declares; each entry is the manifest's own
/// declaration, tagged with the half that declares it.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginMcpContributions")]
pub(super) struct McpDto {
    pub(super) tools: Vec<Value>,
    pub(super) resources: Vec<Value>,
    pub(super) prompts: Vec<Value>,
}

/// The installed manifest's summary.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginManifestSummary")]
pub(super) struct ManifestDto {
    pub(super) id: String,
    pub(super) version: String,
    pub(super) name: String,
    pub(super) risk: String,
    pub(super) license: String,
    pub(super) halves: Vec<&'static str>,
    /// The manifest's GCS block, as the plugin declares it.
    pub(super) gcs: Option<Value>,
    pub(super) permissions: Vec<PermissionDto>,
    pub(super) mcp: McpDto,
}

#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginDetail")]
pub struct DetailDto {
    pub(super) install: InstallDto,
    pub(super) granted_capabilities: Vec<String>,
    pub(super) manifest: ManifestDto,
    /// The host-computed systemd unit name, so no client re-derives it.
    pub(super) unit: String,
    /// The main runner's append-log path.
    pub(super) log_path: String,
    /// Each declared service's append-log path, by service name.
    pub(super) service_logs: BTreeMap<String, String>,
}

/// A plugin's install attestation on the wire: the archive `SIGNATURE` entry
/// and every attested file's digest.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginAttestation")]
pub struct AttestationDto {
    /// The archive's `SIGNATURE` entry, verbatim; `null` for an unsigned
    /// archive.
    signature: Option<String>,
    files: Vec<AttestedFileDto>,
}

/// One attested file.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginAttestedFile")]
struct AttestedFileDto {
    /// Archive-relative path.
    path: String,
    /// Lowercase hex sha256.
    sha256: String,
    /// True for a file fetched at install from a manifest-pinned payload;
    /// absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    payload: bool,
    /// For a file unpacked from an archive payload: that payload's path.
    #[serde(skip_serializing_if = "Option::is_none")]
    unpacked_from: Option<String>,
    /// For a file unpacked from an archive payload: the archive's pinned
    /// sha256.
    #[serde(skip_serializing_if = "Option::is_none")]
    unpacked_sha256: Option<String>,
}

impl From<Attestation> for AttestationDto {
    fn from(attestation: Attestation) -> Self {
        let Attestation { signature, files } = attestation;
        Self {
            signature,
            files: files
                .into_iter()
                .map(|file| {
                    let AttestedFile {
                        path,
                        sha256,
                        payload,
                        unpacked_from,
                        unpacked_sha256,
                    } = file;
                    AttestedFileDto {
                        path,
                        sha256,
                        payload,
                        unpacked_from,
                        unpacked_sha256,
                    }
                })
                .collect(),
        }
    }
}

/// `{ok, plugin_id, services}`: the readiness of each declared service, as
/// the plugin host probes it.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginReadiness")]
pub struct ReadinessDto {
    pub(super) ok: bool,
    pub(super) plugin_id: String,
    /// The plugin host's per-service probe results (empty when none run here).
    pub(super) services: Value,
}
