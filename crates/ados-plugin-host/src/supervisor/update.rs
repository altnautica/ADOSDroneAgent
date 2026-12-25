//! Replacing a running plugin with a newer version: one transaction with a
//! durable record, so an update cut short by a crash or a power loss is
//! completed after the restart.
//!
//! The install record carries `update_in_progress` from just before the old
//! version stops until a version runs again with the grants the plugin held.

use ados_protocol::armed::ArmedProbe;

use super::*;
use crate::state::UpdateInProgress;

impl PluginSupervisor {
    /// The downloader for an install's payloads.
    pub(crate) fn payload_fetcher(&self) -> PayloadFetcher {
        PayloadFetcher {
            install_dir: self.paths.install_dir.clone(),
            profile: self.current_profile.clone(),
            source: self.download.clone(),
        }
    }

    /// Install `prepared` over the running version, give it the grants that
    /// version held and start it. `armed` is asked immediately before the
    /// running version stops; [`LifecycleError::VehicleArmed`] means nothing
    /// was touched. After any other failure the version that is installed is
    /// started again, or left marked for [`finish_update`](Self::finish_update).
    pub(crate) fn apply_update(
        &mut self,
        prepared: PreparedInstall,
        source_path: &Path,
        armed: &dyn ArmedProbe,
    ) -> Result<(), LifecycleError> {
        let id = prepared.checked.contents.manifest.id.clone();
        let mode = InstallMode {
            allow_downgrade: false,
            update: Some(armed),
        };
        match self.install_locked(&prepared, source_path, mode) {
            Ok(_) => self.finish_update(&id),
            Err(LifecycleError::VehicleArmed) => Err(LifecycleError::VehicleArmed),
            Err(e) => {
                if let Err(resume) = self.finish_update(&id) {
                    tracing::warn!(plugin_id = %id, error = %resume, "plugin_update_rollback_start_failed");
                }
                Err(e)
            }
        }
    }

    /// Record, durably, that an update is about to stop `plugin_id`, with the
    /// grants it holds now. Runs under the state lock.
    pub(super) fn record_update_begun(
        &mut self,
        plugin_id: &str,
    ) -> Result<UpdateInProgress, LifecycleError> {
        let install = self.require_install_mut(plugin_id)?;
        let mut grants = state::granted_caps(install);
        // Grants an earlier update could not restore yet.
        if let Some(earlier) = install.update_in_progress.take() {
            grants.extend(earlier.grants);
        }
        let update = UpdateInProgress { grants };
        install.update_in_progress = Some(update.clone());
        save_state(&self.installs, Some(&self.paths.state_path))?;
        Ok(update)
    }

    /// Complete the update recorded on an install: restore the grants the
    /// record holds and start the installed version. The record clears once the
    /// plugin runs; a grant that is refused for now stays recorded. No-op when
    /// no update is in progress.
    pub(crate) fn finish_update(&mut self, plugin_id: &str) -> Result<(), LifecycleError> {
        self.refresh()?;
        let Some(install) = self.find_install(plugin_id) else {
            return Ok(());
        };
        let Some(update) = install.update_in_progress.clone() else {
            return Ok(());
        };
        let held = state::granted_caps(install);
        let recorded_running = install.status == PluginStatus::Running;
        let manifest = self.manifest_for(plugin_id)?;
        let declared = manifest.declared_permissions();
        let mut refused = BTreeSet::new();
        for perm in update.grants.difference(&held) {
            if !declared.contains(perm) {
                continue;
            }
            if let Err(e) = self.grant_permission(plugin_id, perm) {
                tracing::warn!(plugin_id, permission = %perm, error = %e, "plugin_update_regrant_failed");
                refused.insert(perm.clone());
            }
        }
        // A power loss after the stop leaves a record that says running over a
        // unit that is not; enable() would take it at its word.
        if recorded_running
            && manifest.is_subprocess_agent()
            && !self
                .backend
                .is_active(&unit_name_for(plugin_id))
                .unwrap_or(false)
        {
            self.update_record(plugin_id, |i| i.status = PluginStatus::Installed)?;
        }
        self.enable(plugin_id)?;
        if !refused.is_empty() {
            self.update_record(plugin_id, |i| {
                i.update_in_progress = Some(UpdateInProgress { grants: refused })
            })?;
        }
        Ok(())
    }
}
