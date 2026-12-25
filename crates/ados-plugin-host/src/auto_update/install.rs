//! Fetching, verifying and installing a planned update.

use super::*;

fn record(sup: &mut PluginSupervisor, id: &str, version: &str, outcome: &str, error: Option<&str>) {
    if let Err(e) = sup.note_update_attempt(id, version, outcome, error) {
        tracing::warn!(plugin_id = id, error = %e, "auto_update_record_failed");
    }
}

fn notify(sup: &mut PluginSupervisor, id: &str, version: &str, n: Value) -> Outcome {
    if let Err(e) = sup.note_update_notice(id, version, &n) {
        tracing::warn!(plugin_id = id, error = %e, "auto_update_record_failed");
    }
    tracing::info!(plugin_id = id, notice = %n, "auto_update_notify");
    Outcome::Notify
}

fn note_available(sup: &mut PluginSupervisor, id: &str, version: Option<&str>) {
    if let Err(e) = sup.note_update_available(id, version) {
        tracing::warn!(plugin_id = id, error = %e, "auto_update_record_failed");
    }
}

fn fail(sup: &mut PluginSupervisor, id: &str, version: &str, e: String) -> Outcome {
    tracing::warn!(plugin_id = id, error = %e, "auto_update_install_failed");
    record(sup, id, version, "failed", Some(&e));
    Outcome::Failed
}

/// Query the registry for a planned update and download its newer archive.
/// Takes no lock: the download can be large.
pub(super) fn fetch_planned(
    planned: &PlannedUpdate,
    source: &dyn UpdateSource,
) -> Result<FetchedArchive, FetchStop> {
    let install = &planned.install;
    let id = install.plugin_id.as_str();
    let row = match source.latest(id) {
        Ok(Some(row)) => row,
        Ok(None) => return Err(FetchStop::Current),
        Err(e) => {
            tracing::warn!(plugin_id = id, error = %e, "auto_update_registry_query_failed");
            return Err(FetchStop::Failed {
                version: "unknown".to_string(),
                error: e,
            });
        }
    };
    let (Some(latest), Some(current)) = (semver(&row.version), semver(&install.version)) else {
        return Err(FetchStop::Skipped);
    };
    if latest <= current {
        return Err(FetchStop::Current);
    }
    if install.pinned_version.is_some() || !install.auto_update {
        return Err(FetchStop::Available {
            version: row.version,
        });
    }
    // A plugin id is bound to the key that installed it. The registry row
    // names the publishing key, so another key (or none, for a signed
    // install) is refused before anything is downloaded.
    let row_signer = (!row.signer_key_id.is_empty()).then_some(row.signer_key_id.as_str());
    if row_signer != install.signer_id.as_deref() {
        return Err(FetchStop::Notify {
            notice: signer_change_notice(install, &row.version, row_signer),
            version: row.version,
        });
    }
    if row.archive_sha256.trim().is_empty() {
        return Err(FetchStop::Failed {
            version: row.version,
            error: "registry row carries no archive_sha256; refusing an unpinned update"
                .to_string(),
        });
    }
    match fetch_archive(source, &row) {
        Ok(contents) => Ok(FetchedArchive {
            install: install.clone(),
            row,
            contents,
        }),
        Err(error) => Err(FetchStop::Failed {
            version: row.version,
            error,
        }),
    }
}

/// Download the row's archive and parse it.
fn fetch_archive(source: &dyn UpdateSource, row: &VersionRow) -> Result<ArchiveContents, String> {
    if row.download_url.is_empty() {
        return Err("no download_url on registry row".to_string());
    }
    let bytes = source
        .download(&row.download_url, &row.archive_sha256)
        .map_err(|e| format!("download: {e}"))?;
    parse_archive_bytes(bytes).map_err(|e| format!("archive: {e}"))
}

/// Record a planned update that ended before it was ready to install.
pub(super) fn conclude_stop(
    supervisor: &mut PluginSupervisor,
    id: &str,
    stop: FetchStop,
) -> Outcome {
    match stop {
        FetchStop::Skipped => Outcome::Skipped,
        FetchStop::Current => {
            note_available(supervisor, id, None);
            Outcome::Skipped
        }
        FetchStop::Available { version } => {
            note_available(supervisor, id, Some(&version));
            Outcome::Skipped
        }
        FetchStop::Notify { version, notice } => notify(supervisor, id, &version, notice),
        FetchStop::Failed { version, error } => fail(supervisor, id, &version, error),
    }
}

/// The install as it is now, when it is still the enabled version (and
/// preference) the plan saw. Anything that changed during a download is left
/// for the next cycle.
fn still_planned(
    supervisor: &mut PluginSupervisor,
    planned: &PluginInstall,
) -> Option<PluginInstall> {
    if let Err(e) = supervisor.refresh() {
        tracing::warn!(error = %e, "auto_update_state_unreadable");
        return None;
    }
    let install = supervisor.find_install(&planned.plugin_id)?;
    if install.version != planned.version
        || install.pinned_version.is_some()
        || !install.auto_update
        || !matches!(
            install.status,
            PluginStatus::Enabled | PluginStatus::Running
        )
    {
        tracing::info!(plugin_id = %planned.plugin_id, "auto_update_install_changed_during_fetch");
        return None;
    }
    Some(install.clone())
}

/// Check a fetched archive against the install: the update to go ahead with,
/// or the outcome that ends it. Every check reads the manifest that would be
/// installed. Runs under the supervisor lock.
pub(super) fn approve_fetched(
    supervisor: &mut PluginSupervisor,
    fetched: FetchedArchive,
    board: Option<&BoardId>,
) -> Result<ApprovedUpdate, Outcome> {
    let FetchedArchive {
        install: planned,
        row,
        contents,
    } = fetched;
    let id = planned.plugin_id.as_str();
    let Some(install) = still_planned(supervisor, &planned) else {
        return Err(Outcome::Skipped);
    };
    let (Some(latest), Some(current)) = (semver(&row.version), semver(&install.version)) else {
        return Err(Outcome::Skipped);
    };
    let remote = &contents.manifest;
    if remote.id != id {
        let e = format!("archive is plugin {}, not {id}", remote.id);
        return Err(fail(supervisor, id, &row.version, e));
    }
    if remote.version != row.version {
        let e = format!(
            "archive is version {} but the registry row is {}",
            remote.version, row.version
        );
        return Err(fail(supervisor, id, &row.version, e));
    }
    // The registry's claim is not proof: the archive's own verified signer is
    // what the install would record.
    let signer = match supervisor.verified_signer(&contents) {
        Ok(signer) => signer,
        Err(e) => {
            return Err(fail(
                supervisor,
                id,
                &row.version,
                format!("signature: {e}"),
            ))
        }
    };
    if signer.as_deref() != install.signer_id.as_deref() {
        let n = signer_change_notice(&install, &row.version, signer.as_deref());
        return Err(notify(supervisor, id, &row.version, n));
    }
    if latest.0 > current.0 {
        let n = notice(&install, &row.version, "major_bump");
        return Err(notify(supervisor, id, &row.version, n));
    }
    if board.is_some_and(|b| !remote.compatibility.supports_board(b)) {
        let n = notice(&install, &row.version, "board_mismatch");
        return Err(notify(supervisor, id, &row.version, n));
    }
    let current_manifest = supervisor.installed_manifest(id).ok();
    if let Some(n) = surface_notice(&install, current_manifest.as_ref(), remote, &row.version) {
        return Err(notify(supervisor, id, &row.version, n));
    }
    match supervisor.check_contents(contents) {
        Ok(checked) => Ok(ApprovedUpdate {
            install,
            row,
            checked,
            payloads: supervisor.payload_fetcher(),
        }),
        Err(e) => Err(fail(supervisor, id, &row.version, format!("install: {e}"))),
    }
}

/// The notice for an update that changes what the plugin may do: any change to
/// the declared permission set, added or removed, or to its code surface, is
/// the operator's to approve.
fn surface_notice(
    install: &PluginInstall,
    current: Option<&PluginManifest>,
    remote: &PluginManifest,
    version: &str,
) -> Option<Value> {
    let current_declared = current
        .map(PluginManifest::declared_permissions)
        .unwrap_or_default();
    let remote_declared = remote.declared_permissions();
    if remote_declared != current_declared {
        let mut n = notice(install, version, "permission_delta");
        n["new_permissions"] = json!(remote_declared
            .difference(&current_declared)
            .collect::<Vec<_>>());
        n["removed_permissions"] = json!(current_declared
            .difference(&remote_declared)
            .collect::<Vec<_>>());
        return Some(n);
    }
    (current.map(CodeSurface::of) != Some(CodeSurface::of(remote)))
        .then(|| notice(install, version, "code_surface_change"))
}

/// Download an approved update's payloads. Takes no lock, and the installed
/// version keeps running whatever happens here.
pub(super) fn fetch_payloads(approved: ApprovedUpdate) -> Result<ReadyUpdate, FetchStop> {
    let ApprovedUpdate {
        install,
        row,
        checked,
        payloads,
    } = approved;
    match payloads.prepare(checked) {
        Ok(prepared) => Ok(ReadyUpdate {
            install,
            row,
            prepared,
        }),
        Err(e) => Err(FetchStop::Failed {
            version: row.version,
            error: format!("payloads: {e}"),
        }),
    }
}

/// Replace the running version with a ready update. Runs under the supervisor
/// lock.
pub(super) fn install_ready(
    supervisor: &mut PluginSupervisor,
    ready: ReadyUpdate,
    armed: &dyn ArmedProbe,
) -> Outcome {
    let ReadyUpdate {
        install,
        row,
        prepared,
    } = ready;
    let id = install.plugin_id.as_str();
    if still_planned(supervisor, &install).is_none() {
        return Outcome::Skipped;
    }
    match supervisor.apply_update(prepared, Path::new(&row.download_url), armed) {
        Ok(()) => {
            record(supervisor, id, &row.version, "success", None);
            tracing::info!(plugin_id = id, from = %install.version, to = %row.version, "auto_update_installed");
            Outcome::SilentInstall
        }
        Err(LifecycleError::VehicleArmed) => Outcome::Deferred,
        Err(e) => fail(supervisor, id, &row.version, format!("install: {e}")),
    }
}

/// Complete every update that was cut short: by a failed start, or by a
/// restart of this process or the board. One that cannot complete keeps its
/// record for the next attempt. While the vehicle counts as `armed` a plugin
/// that is recorded as running is left alone, since restoring a grant can
/// restart it.
pub fn resume_updates(supervisor: &mut PluginSupervisor, armed: bool) {
    if let Err(e) = supervisor.refresh() {
        tracing::warn!(error = %e, "auto_update_state_unreadable");
        return;
    }
    let pending: Vec<String> = supervisor
        .installs()
        .iter()
        .filter(|i| i.update_in_progress.is_some())
        .filter(|i| !(armed && i.status == PluginStatus::Running))
        .map(|i| i.plugin_id.clone())
        .collect();
    for id in pending {
        match supervisor.finish_update(&id) {
            Ok(()) => tracing::info!(plugin_id = %id, "auto_update_resumed"),
            Err(e) => tracing::warn!(plugin_id = %id, error = %e, "auto_update_resume_failed"),
        }
    }
}

pub(super) fn stamp_check(supervisor: &mut PluginSupervisor, plugin_id: &str) {
    if let Err(e) = supervisor.note_update_check(plugin_id, now_ms()) {
        tracing::warn!(plugin_id, error = %e, "auto_update_check_stamp_failed");
    }
}
