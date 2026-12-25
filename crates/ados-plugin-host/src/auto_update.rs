//! Daily auto-update check for installed plugins.
//!
//! Once a day every enabled install is compared with the newest version the
//! plugin registry publishes, and one of four things happens:
//!
//! * **silent install**: a patch or minor bump with an unchanged permission set
//!   and code surface on a still-supported board, signed by the key the
//!   installed version was, for a plugin that is not pinned and has auto-update
//!   on. The archive is downloaded (it must be pinned by sha256), parsed, and
//!   every check below runs on the manifest inside it, the one that would be
//!   installed, never on the registry's copy. Its signer and every install gate
//!   are checked and its payloads are downloaded while the running version
//!   keeps running; only then is it replaced, the prior grants are restored and
//!   the plugin is started. A refused archive or a failed download leaves the
//!   running version untouched.
//! * **notify**: a major bump, a permission change, a change to what the
//!   plugin can run (risk, declared services, spawn allowlist, binaries,
//!   payload files), a board the new version drops, or a different signer
//!   (another key, or an unsigned archive for a signed install). The notice is
//!   recorded on the install (its last attempt, and the version as
//!   `update_available`, which the plugin routes serve) and the operator
//!   decides; a signer change needs a remove and a fresh install.
//! * **skipped**: pinned or auto-update off (a newer version is still recorded
//!   as `update_available`), nothing newer, or no registry row (either clears
//!   it).
//! * **deferred**: the vehicle counts as armed (unknown or stale state counts
//!   as armed) before the cycle, after a download, or at the moment the running
//!   version would stop. An update stops the plugin, and a plugin feeding pose
//!   or setpoints must not stop in the air. The cycle is rechecked every
//!   [`RESUME_INTERVAL`].
//! * **failed**: registry, download, archive, install or enable error,
//!   recorded on the install so the GCS shows it. The next daily check
//!   retries.
//!
//! An update that has stopped the running version is recorded on the install
//! as `update_in_progress` with the grants the plugin held. One that is cut
//! short there (a version that does not start, a crash, a power loss) is
//! completed by the loop every [`RESUME_INTERVAL`], across restarts, until a
//! version runs or the operator enables, disables or removes the plugin.
//!
//! The engine is transport-free: the registry query and the archive download
//! go through [`UpdateSource`] ([`crate::registry::RegistryUpdateSource`] on a
//! node). A cycle is planned, each archive is checked and each update is
//! installed under the supervisor lock; the archive and payload downloads
//! between those steps run without it, so a large download never blocks
//! another lifecycle call.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ados_protocol::armed::ArmedProbe;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::archive::{parse_archive_bytes, ArchiveContents};
use crate::errors::LifecycleError;
use crate::manifest::{BoardId, PluginManifest};
use crate::state::{now_ms, PluginInstall, PluginStatus};
use crate::supervisor::{
    CheckedInstall, PayloadFetcher, PluginSupervisor, PreparedInstall, SIGNER_CHANGE_REASON,
};

mod install;
mod notice;

pub use install::resume_updates;
use install::{
    approve_fetched, conclude_stop, fetch_payloads, fetch_planned, install_ready, stamp_check,
};
use notice::{notice, signer_change_notice};

/// The fixed interval between checks. A failed check waits for the next one;
/// there is no attempt cap.
pub const DAILY_INTERVAL: Duration = Duration::from_secs(24 * 3600);

/// Delay before the first check, so it does not race the rest of boot.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);

/// The fixed interval between attempts to complete an update that was cut
/// short, and between rechecks of a deferred cycle. There is no attempt cap.
pub const RESUME_INTERVAL: Duration = Duration::from_secs(60);

/// The newest published version of a plugin, as the registry reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionRow {
    pub version: String,
    pub download_url: String,
    pub archive_sha256: String,
    /// The key the publisher signed the archive with, as the registry
    /// records it; empty for an unsigned row.
    pub signer_key_id: String,
}

/// The transport the engine runs over. Blocking: the engine runs on the
/// blocking pool alongside the supervisor's own filesystem and `systemctl`
/// work.
pub trait UpdateSource: Send + Sync {
    /// Whether the registry can be queried at all (a registry URL is set and
    /// reachable). `false` skips the whole cycle.
    fn ready(&self) -> bool;
    /// The newest version row for `plugin_id`, `Ok(None)` when the registry
    /// has no row. Implementations fetch the registry payload and hand it to
    /// [`latest_version_row`].
    fn latest(&self, plugin_id: &str) -> Result<Option<VersionRow>, String>;
    /// Download `url` (allowlist + size cap) and verify it against `sha256`.
    fn download(&self, url: &str, sha256: &str) -> Result<Vec<u8>, String>;
}

/// What one plugin's check did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    SilentInstall,
    Notify,
    Skipped,
    Failed,
    /// The vehicle counts as armed; nothing was touched.
    Deferred,
}

/// The newest version row out of a registry `{plugin, versions}` payload
/// (versions are ordered newest first). An `error` body is an error.
pub fn latest_version_row(payload: &Value) -> Result<Option<VersionRow>, String> {
    if payload.get("plugin").is_none() {
        if let Some(err) = payload.get("error") {
            return Err(format!("registry error: {err}"));
        }
    }
    let Some(row) = payload
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|v| v.first())
    else {
        return Ok(None);
    };
    let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(Some(VersionRow {
        version: text("version"),
        download_url: text("download_url"),
        archive_sha256: text("archive_sha256"),
        signer_key_id: text("signer_key_id"),
    }))
}

fn semver(v: &str) -> Option<(u64, u64, u64)> {
    let base = v.split(['-', '+']).next().unwrap_or(v);
    let mut parts = base.split('.').map(|p| p.parse::<u64>());
    let major = parts.next()?.ok()?;
    let minor = parts.next().unwrap_or(Ok(0)).ok()?;
    let patch = parts.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

/// What a manifest lets the plugin run: its risk label, declared services,
/// spawn allowlist, binaries and payload files. A change to any of it is the
/// operator's to approve, like a permission change.
#[derive(Debug, PartialEq)]
struct CodeSurface {
    risk: String,
    services: Option<serde_norway::Value>,
    spawn: Vec<String>,
    binaries: BTreeMap<String, BTreeMap<String, String>>,
    payloads: BTreeSet<String>,
}

/// One install a cycle will check: a snapshot of its record, taken under the
/// supervisor lock.
#[derive(Debug, Clone)]
struct PlannedUpdate {
    install: PluginInstall,
}

/// A planned update's newer archive, downloaded and parsed without the lock.
struct FetchedArchive {
    install: PluginInstall,
    row: VersionRow,
    contents: ArchiveContents,
}

/// An update that passed every check, with what its payloads need to be
/// downloaded without the lock.
struct ApprovedUpdate {
    install: PluginInstall,
    row: VersionRow,
    checked: CheckedInstall,
    payloads: PayloadFetcher,
}

/// An update with everything it needs on disk.
struct ReadyUpdate {
    install: PluginInstall,
    row: VersionRow,
    prepared: PreparedInstall,
}

/// Why a planned update ended before it was ready to install.
enum FetchStop {
    Skipped,
    /// The registry has nothing newer (or no row): clears `update_available`.
    Current,
    /// Newer, but pinned or with auto-update off: recorded, never installed.
    Available {
        version: String,
    },
    Notify {
        version: String,
        notice: Value,
    },
    Failed {
        version: String,
        error: String,
    },
}

/// The enabled installs to check this cycle. Runs under the supervisor lock.
fn plan_cycle(supervisor: &mut PluginSupervisor) -> Vec<PlannedUpdate> {
    if let Err(e) = supervisor.refresh() {
        tracing::warn!(error = %e, "auto_update_state_unreadable");
        return Vec::new();
    }
    supervisor
        .installs()
        .iter()
        .filter(|i| matches!(i.status, PluginStatus::Enabled | PluginStatus::Running))
        .map(|install| PlannedUpdate {
            install: install.clone(),
        })
        .collect()
}

/// One pass over every enabled install. Every checked install gets its check
/// time stamped, whatever the outcome. `None` when the vehicle counts as
/// armed, before the cycle or by the time an update would be installed: the
/// caller rechecks soon instead of a day later.
pub fn run_cycle(
    supervisor: &Mutex<PluginSupervisor>,
    source: &dyn UpdateSource,
    board: Option<&BoardId>,
    armed: &dyn ArmedProbe,
) -> Option<Vec<(String, Outcome)>> {
    if armed.treated_as_armed() {
        tracing::warn!("plugin_auto_update_deferred_armed");
        return None;
    }
    let plans = plan_cycle(&mut lock(supervisor));
    let mut results = Vec::with_capacity(plans.len());
    for planned in plans {
        let outcome = update_one(supervisor, &planned, source, board, armed);
        let id = planned.install.plugin_id;
        if outcome == Outcome::Deferred {
            tracing::warn!(plugin_id = %id, "plugin_auto_update_deferred_armed");
            return None;
        }
        stamp_check(&mut lock(supervisor), &id);
        results.push((id, outcome));
    }
    Some(results)
}

fn lock(supervisor: &Mutex<PluginSupervisor>) -> MutexGuard<'_, PluginSupervisor> {
    supervisor.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Take one planned update as far as it goes, holding the supervisor for the
/// checks and the install but for neither download.
fn update_one(
    supervisor: &Mutex<PluginSupervisor>,
    planned: &PlannedUpdate,
    source: &dyn UpdateSource,
    board: Option<&BoardId>,
    armed: &dyn ArmedProbe,
) -> Outcome {
    let id = &planned.install.plugin_id;
    let fetched = match fetch_planned(planned, source) {
        Ok(fetched) => fetched,
        Err(stop) => return conclude_stop(&mut lock(supervisor), id, stop),
    };
    if armed.treated_as_armed() {
        return Outcome::Deferred;
    }
    let approved = approve_fetched(&mut lock(supervisor), fetched, board);
    let approved = match approved {
        Ok(approved) => approved,
        Err(outcome) => return outcome,
    };
    let ready = match fetch_payloads(approved) {
        Ok(ready) => ready,
        Err(stop) => return conclude_stop(&mut lock(supervisor), id, stop),
    };
    install_ready(&mut lock(supervisor), ready, armed)
}

/// Complete interrupted updates every [`RESUME_INTERVAL`], and run the check
/// once after [`FIRST_CHECK_DELAY`] and then every [`DAILY_INTERVAL`], until
/// `shutdown` turns true. A cycle whose source is not ready (registry
/// unreachable) or that is deferred because the vehicle counts as armed keeps
/// its due time, so it runs at the first recheck that can.
pub async fn run_daily_loop(
    supervisor: Arc<Mutex<PluginSupervisor>>,
    source: Arc<dyn UpdateSource>,
    board: Option<BoardId>,
    probe: Arc<dyn ArmedProbe>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut next_cycle = tokio::time::Instant::now() + FIRST_CHECK_DELAY;
    loop {
        let wake = next_cycle.min(tokio::time::Instant::now() + RESUME_INTERVAL);
        tokio::select! {
            _ = tokio::time::sleep_until(wake) => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() { return; }
                continue;
            }
        }
        let cycle_due = tokio::time::Instant::now() >= next_cycle;
        let (sup, src, board, probe) = (
            Arc::clone(&supervisor),
            Arc::clone(&source),
            board.clone(),
            Arc::clone(&probe),
        );
        // The readiness probe can resolve and dial, so it runs on the blocking
        // pool with the cycle.
        let joined = tokio::task::spawn_blocking(move || {
            resume_updates(&mut lock(&sup), probe.treated_as_armed());
            let run_cycle_now = cycle_due && src.ready();
            if cycle_due && !run_cycle_now {
                tracing::debug!("auto_update_skip_registry_unreachable");
            }
            run_cycle_now.then(|| run_cycle(&sup, src.as_ref(), board.as_ref(), probe.as_ref()))
        })
        .await;
        // Deferred (armed) or not run (registry unreachable): the cycle keeps
        // its due time and runs at the first recheck that can.
        let deferred = matches!(joined, Ok(Some(None)) | Ok(None));
        if cycle_due && !deferred {
            next_cycle = tokio::time::Instant::now() + DAILY_INTERVAL;
        }
        match joined {
            Ok(Some(Some(results))) => {
                tracing::info!(checked = results.len(), "auto_update_cycle_done")
            }
            Ok(Some(None)) | Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "auto_update_cycle_crashed"),
        }
    }
}

#[cfg(test)]
mod tests;
