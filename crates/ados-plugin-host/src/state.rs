//! Persistent plugin install state.
//!
//! Records what is installed, what is enabled, and what permissions are granted
//! on this device. The controller reconciles against this state on boot and
//! after any lifecycle transition; the GCS reads it via the plugins REST API.
//!
//! State file at `/var/ados/state/plugin-state.json`, shape:
//!
//! ```json
//! {
//!   "schema": 1,
//!   "installs": [ { "plugin_id": "...", "version": "...", ... } ]
//! }
//! ```
//!
//! The write is durable (tmp + fsync + rename + dir fsync, mode 0600) and serialized under an advisory file
//! lock held on a sidecar `.lock` file so two concurrent install/remove flows
//! on the same host do not corrupt the file. The auto-update fields default
//! safely so older state files load clean.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::errors::LifecycleError;

/// Default state-file path.
pub const PLUGIN_STATE_PATH: &str = "/var/ados/state/plugin-state.json";

/// Plugin lifecycle status. Serializes lowercase to match the Python
/// `PluginStatus` literal set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginStatus {
    Installed,
    Enabled,
    Running,
    Disabled,
    Failed,
    Incompatible,
}

/// Where the plugin came from. Serializes snake_case to match the Python
/// `PluginSource` literal set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSource {
    LocalFile,
    GitUrl,
    Registry,
}

/// One permission grant record. `granted_at` / `revoked_at` are epoch
/// milliseconds (matching the Python `_now_ms`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionGrant {
    pub granted: bool,
    pub granted_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
}

/// One install record. The four auto-update fields default safely so older
/// state files load without migration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInstall {
    pub plugin_id: String,
    pub version: String,
    pub source: PluginSource,
    pub source_uri: Option<String>,
    /// The signer whose Ed25519 signature verified at install; `None` for an
    /// unsigned archive or one whose signature did not verify. Never the id an
    /// archive merely declares.
    pub signer_id: Option<String>,
    pub manifest_hash: String,
    pub status: PluginStatus,
    pub installed_at: i64,
    #[serde(default)]
    pub enabled_at: Option<i64>,
    #[serde(default)]
    pub failure_reason: Option<String>,
    #[serde(default)]
    pub permissions: BTreeMap<String, PermissionGrant>,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default)]
    pub pinned_version: Option<String>,
    #[serde(default)]
    pub last_update_check_at: Option<i64>,
    #[serde(default)]
    pub last_update_attempt: Option<serde_json::Value>,
    /// An auto-update is replacing this plugin, or was cut short doing it. Set
    /// before the running version stops and cleared once a version runs again
    /// with these grants; until then the update loop completes it, across
    /// restarts, unless the operator enables, disables or removes the plugin.
    #[serde(default)]
    pub update_in_progress: Option<UpdateInProgress>,
    /// The plugin's resolved model-delivery status, one entry per declared model
    /// (`{state, model_id, runtime, path, reason}`). Written by the Python
    /// resolver on install/configure; the Rust host reads it to serve
    /// `vision.read_model`. Kept as opaque JSON so the Rust side neither owns the
    /// shape nor strips it on a round-trip save (before this field existed serde
    /// silently dropped it, so a Rust save wiped the Python-written status).
    #[serde(default)]
    pub model_status: Option<serde_json::Value>,
    /// The plugin's per-service runtime status, opaque here for the same
    /// round-trip-preservation reason as `model_status`.
    #[serde(default)]
    pub service_status: Option<serde_json::Value>,
    /// The signer or archive was revoked while the vehicle was armed: the
    /// disable is deferred until disarm, and the record says so.
    #[serde(default)]
    pub revocation_pending: bool,
    /// Lowercase sha256 hex of the installed `.adosplug`, so a revoked archive
    /// digest also blocks enable. `None` for a built-in or an older record.
    #[serde(default)]
    pub archive_sha256: Option<String>,
    /// A newer registry version this install has not taken: one the operator
    /// must decide on, or any newer version of a pinned install or one with
    /// auto-update off. Cleared when a check finds nothing newer and whenever
    /// an install replaces the record.
    #[serde(default)]
    pub update_available: Option<UpdateAvailable>,
}

/// An update that has not completed: the permissions the plugin held when it
/// began, which the replaced record does not carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInProgress {
    pub grants: BTreeSet<String>,
}

/// A newer version the registry publishes for an install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAvailable {
    pub version: String,
}

fn default_true() -> bool {
    true
}

/// On-disk wrapper carrying the schema version.
#[derive(Debug, Serialize, Deserialize)]
struct StateFile {
    schema: u32,
    #[serde(default)]
    installs: Vec<PluginInstall>,
}

/// Current epoch milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn state_path(path: Option<&Path>) -> PathBuf {
    path.map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(PLUGIN_STATE_PATH))
}

/// Load the install list. A missing file returns an empty list; a malformed
/// file returns an empty list (mirroring the Python `load_state` tolerance).
/// Individual entries that fail to deserialize are skipped rather than
/// aborting the whole load.
pub fn load_state(path: Option<&Path>) -> Vec<PluginInstall> {
    load_state_checked(path).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "plugin_state_read_failed");
        Vec::new()
    })
}

/// Load the install list, telling "no state yet" apart from "state could not be
/// read". A missing file is `Ok(empty)`; a read error, a JSON parse error or a
/// document without an `installs` array is `Err`. A caller that acts on the
/// ABSENCE of an install (the reconciler tears a plugin down when it is not
/// listed) must use this, so one failed read is not taken as "nothing enabled".
/// Individual entries that fail to deserialize are still skipped.
pub fn load_state_checked(path: Option<&Path>) -> Result<Vec<PluginInstall>, String> {
    let target = state_path(path);
    let raw = match std::fs::read_to_string(&target) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("read {}: {e}", target.display())),
    };
    // Parse the wrapper loosely so one bad entry does not lose the rest.
    let value: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", target.display()))?;
    let Some(serde_json::Value::Array(installs)) = value.get("installs") else {
        return Err(format!("{} has no installs list", target.display()));
    };
    let mut out = Vec::with_capacity(installs.len());
    for entry in installs {
        match serde_json::from_value::<PluginInstall>(entry.clone()) {
            Ok(install) => out.push(install),
            Err(e) => {
                tracing::warn!(error = %e, "plugin_state_entry_skipped");
            }
        }
    }
    Ok(out)
}

/// Durably persist the install list through
/// [`ados_protocol::sidecar::write_durable`]: a power cut leaves the old file
/// or the new one, never a truncated mix. The file is created owner-only
/// (0600) and the mode is kept across rewrites.
pub fn save_state(installs: &[PluginInstall], path: Option<&Path>) -> Result<(), LifecycleError> {
    let target = state_path(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let payload = StateFile {
        schema: 1,
        installs: installs.to_vec(),
    };
    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| LifecycleError::Io(std::io::Error::other(e)))?;
    ensure_owner_only(&target)?;
    ados_protocol::sidecar::write_durable(&target, json.as_bytes())?;
    Ok(())
}

/// Give the state file mode 0600 before the durable write, which carries the
/// existing file's mode over to its replacement.
#[cfg(unix)]
fn ensure_owner_only(target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if target.exists() {
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o600))
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(target)
            .map(drop)
    }
}

#[cfg(not(unix))]
fn ensure_owner_only(_target: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Append `.<suffix>` to a path's file name (so `state.json` -> `state.json.tmp`
/// and `state.json.lock`), matching Python's `Path.with_suffix(suffix + extra)`
/// behavior of *adding* a suffix to the full name rather than replacing it.
fn with_added_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Block-mode advisory file lock around a state read-modify-write.
///
/// The lock is held on the sibling `.lock` file (not on `state.json` itself) so
/// the atomic rename in [`save_state`] does not invalidate the lock fd. It is a
/// real `flock(LOCK_EX)` held by an owning [`nix::fcntl::Flock`] guard that
/// releases on drop, on Linux and macOS alike: every writer of the state file
/// (the plugin host, the control plane, the cloud relay) takes it.
///
/// Non-unix hosts hold the same exclusive lock through std's [`File::lock`],
/// released when the file closes on drop.
///
/// [`File::lock`]: std::fs::File::lock
pub struct StateLock {
    #[cfg(unix)]
    _flock: nix::fcntl::Flock<std::fs::File>,
    #[cfg(not(unix))]
    _file: std::fs::File,
}

impl StateLock {
    /// Acquire the lock for the state file at `path` (or the default path).
    pub fn acquire(path: Option<&Path>) -> Result<StateLock, LifecycleError> {
        let target = state_path(path);
        let lock_path = with_added_suffix(&target, ".lock");
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // The lock file is a flock target only; never truncate it.
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        #[cfg(unix)]
        {
            let flock = nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusive)
                .map_err(|(_, e)| LifecycleError::Io(std::io::Error::other(e)))?;
            Ok(StateLock { _flock: flock })
        }
        #[cfg(not(unix))]
        {
            file.lock()?;
            Ok(StateLock { _file: file })
        }
    }
}

/// Find an install by id.
pub fn find_install<'a>(
    installs: &'a [PluginInstall],
    plugin_id: &str,
) -> Option<&'a PluginInstall> {
    installs.iter().find(|i| i.plugin_id == plugin_id)
}

/// Find a mutable install by id.
pub fn find_install_mut<'a>(
    installs: &'a mut [PluginInstall],
    plugin_id: &str,
) -> Option<&'a mut PluginInstall> {
    installs.iter_mut().find(|i| i.plugin_id == plugin_id)
}

/// Insert or replace an install by id, returning the new list.
pub fn upsert_install(
    mut installs: Vec<PluginInstall>,
    install: PluginInstall,
) -> Vec<PluginInstall> {
    installs.retain(|i| i.plugin_id != install.plugin_id);
    installs.push(install);
    installs
}

/// Remove an install by id, returning the new list.
pub fn remove_install(installs: Vec<PluginInstall>, plugin_id: &str) -> Vec<PluginInstall> {
    installs
        .into_iter()
        .filter(|i| i.plugin_id != plugin_id)
        .collect()
}

/// Grant a permission on an install (epoch-ms timestamp).
pub fn grant_permission(install: &mut PluginInstall, permission_id: &str) {
    install.permissions.insert(
        permission_id.to_string(),
        PermissionGrant {
            granted: true,
            granted_at: Some(now_ms()),
            revoked_at: None,
        },
    );
}

/// Revoke a granted permission. A permission that was never granted is left
/// untouched (matching the Python early-return).
pub fn revoke_permission(install: &mut PluginInstall, permission_id: &str) {
    if let Some(grant) = install.permissions.get_mut(permission_id) {
        grant.granted = false;
        grant.revoked_at = Some(now_ms());
    }
}

/// Whether a permission is currently granted.
pub fn is_permission_granted(install: &PluginInstall, permission_id: &str) -> bool {
    install
        .permissions
        .get(permission_id)
        .map(|g| g.granted)
        .unwrap_or(false)
}

/// The set of capability ids currently granted to an install. Capability ids
/// are the granted permission ids (the gate checks `token.granted_caps`
/// against the method's required capability): the permission keys of the
/// install record whose grant is set.
pub fn granted_caps(install: &PluginInstall) -> std::collections::BTreeSet<String> {
    install
        .permissions
        .iter()
        .filter(|(_, g)| g.granted)
        .map(|(k, _)| k.clone())
        .collect()
}

/// Drop any granted permission the manifest no longer declares.
///
/// **Security** — defends against a tampered state file granting permissions
/// the plugin never asked for. Called on every load so the in-memory
/// representation is always a subset of what the manifest authorizes.
pub fn filter_permissions_against_manifest(
    install: &mut PluginInstall,
    declared: &std::collections::BTreeSet<String>,
) {
    let bad: Vec<String> = install
        .permissions
        .keys()
        .filter(|k| !declared.contains(*k))
        .cloned()
        .collect();
    if bad.is_empty() {
        return;
    }
    tracing::warn!(
        plugin_id = %install.plugin_id,
        dropped = ?bad,
        "plugin_state_permission_filtered"
    );
    install.permissions.retain(|k, _| declared.contains(k));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PluginInstall {
        PluginInstall {
            plugin_id: "com.example.thermal".into(),
            version: "1.0.0".into(),
            source: PluginSource::LocalFile,
            source_uri: Some("/tmp/x.adosplug".into()),
            signer_id: Some("altnautica-2026-A".into()),
            manifest_hash: "abc".into(),
            status: PluginStatus::Installed,
            installed_at: 1_700_000_000_000,
            enabled_at: None,
            failure_reason: None,
            permissions: BTreeMap::new(),
            auto_update: true,
            pinned_version: None,
            last_update_check_at: None,
            last_update_attempt: None,
            update_in_progress: None,
            update_available: None,
            model_status: None,
            service_status: None,
            revocation_pending: false,
            archive_sha256: None,
        }
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-state.json");
        let mut inst = sample();
        grant_permission(&mut inst, "hardware.spi");
        save_state(&[inst.clone()], Some(&path)).unwrap();

        let loaded = load_state(Some(&path));
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].plugin_id, "com.example.thermal");
        assert!(is_permission_granted(&loaded[0], "hardware.spi"));
        // The on-disk file carries the schema wrapper.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"schema\": 1"), "{raw}");
    }

    #[cfg(unix)]
    #[test]
    fn save_state_uses_write_durable_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-state.json");
        save_state(&[sample()], Some(&path)).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // A rewrite keeps the mode and leaves no temp file behind.
        save_state(&[], Some(&path)).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["plugin-state.json".to_string()]);
        // A crash that left only a temp file loads the previous state.
        std::fs::write(dir.path().join("plugin-state.json.tmp-1"), b"{trunc").unwrap();
        assert!(load_state_checked(Some(&path)).unwrap().is_empty());
        // The new fields default on an older record.
        let raw = serde_json::to_value(sample()).unwrap();
        let mut obj = raw.as_object().unwrap().clone();
        obj.remove("revocation_pending");
        obj.remove("archive_sha256");
        let back: PluginInstall = serde_json::from_value(obj.into()).unwrap();
        assert!(!back.revocation_pending && back.archive_sha256.is_none());
    }

    #[test]
    fn missing_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.json");
        assert!(load_state(Some(&path)).is_empty());
    }

    #[test]
    fn lock_acquires_and_releases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-state.json");
        // Acquire, drop, re-acquire: must not deadlock on a single thread.
        {
            let _g = StateLock::acquire(Some(&path)).unwrap();
        }
        let _g2 = StateLock::acquire(Some(&path)).unwrap();
        // The sidecar .lock file is created next to the state path.
        assert!(dir.path().join("plugin-state.json.lock").exists());
    }

    #[test]
    fn filter_drops_undeclared_permissions() {
        let mut inst = sample();
        grant_permission(&mut inst, "hardware.spi");
        grant_permission(&mut inst, "mission.write");
        let mut declared = BTreeSet::new();
        declared.insert("hardware.spi".to_string());
        filter_permissions_against_manifest(&mut inst, &declared);
        assert!(inst.permissions.contains_key("hardware.spi"));
        assert!(!inst.permissions.contains_key("mission.write"));
    }

    #[test]
    fn upsert_and_remove() {
        let installs = vec![sample()];
        let mut other = sample();
        other.plugin_id = "com.example.other".into();
        let installs = upsert_install(installs, other);
        assert_eq!(installs.len(), 2);
        // Upsert with the same id replaces rather than duplicates.
        let installs = upsert_install(installs, sample());
        assert_eq!(installs.len(), 2);
        let installs = remove_install(installs, "com.example.thermal");
        assert_eq!(installs.len(), 1);
        assert_eq!(installs[0].plugin_id, "com.example.other");
    }

    #[test]
    fn revoke_keeps_record_but_flips_granted() {
        let mut inst = sample();
        grant_permission(&mut inst, "hardware.spi");
        revoke_permission(&mut inst, "hardware.spi");
        assert!(!is_permission_granted(&inst, "hardware.spi"));
        assert!(inst.permissions["hardware.spi"].revoked_at.is_some());
        // Revoking an ungranted permission is a no-op.
        revoke_permission(&mut inst, "never.granted");
        assert!(!inst.permissions.contains_key("never.granted"));
    }

    #[test]
    fn older_state_without_autoupdate_fields_loads() {
        // A v1-era entry that lacks the four auto-update fields must load with
        // safe defaults (auto_update true, the rest null).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-state.json");
        let legacy = r#"{
          "schema": 1,
          "installs": [
            {
              "plugin_id": "com.example.old",
              "version": "1.0.0",
              "source": "local_file",
              "source_uri": null,
              "signer_id": null,
              "manifest_hash": "h",
              "status": "installed",
              "installed_at": 1700000000000
            }
          ]
        }"#;
        std::fs::write(&path, legacy).unwrap();
        let loaded = load_state(Some(&path));
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].auto_update);
        assert!(loaded[0].pinned_version.is_none());
    }
}
