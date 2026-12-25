//! Put the previous build back after an upgrade that failed or was cut short.
//!
//! An upgrade records what it changes in its [`transaction`] before it changes
//! it. [`roll_back`] undoes exactly that: every replaced binary returns from
//! its retained `<dest>.prev`, every added one is removed, the node's config
//! files, the agent wheel and the systemd units return from their saved copies,
//! and the services are moved onto the result ([`restart`]). A half-applied
//! upgrade therefore leaves the node on the build it was running before, never
//! on a mix of new binaries and old units or config.
//!
//! It runs in two places: at the end of a run whose required step failed, and
//! at the start of the next run after one that never ended (a kill, a power
//! cut). Every restore can be repeated, so a rollback that is itself cut short
//! is simply run again.

use std::path::{Path, PathBuf};

use ados_config::store::replace_config;

use crate::cycle::{self, HostServices, Placement, Services, SUPERVISOR_UNIT};
use crate::env;
use crate::steps::fetch_binaries::{link_over, prev_sibling};

pub mod restart;
pub mod transaction;
pub mod units;

use restart::{read_units, restart_plan, units_running, units_under, RestartPlan, UNIT_DIRS};
use transaction::{flush_node, SavedFile, State, Transaction};

/// The node a rollback acts on. Every edge that is not a plain file is
/// injected, so the whole rollback runs in a test.
pub struct Node<'a> {
    /// The systemd unit directories, the managed one first.
    pub unit_dirs: Vec<PathBuf>,
    /// The agent virtualenv.
    pub venv_dir: PathBuf,
    /// The service manager.
    pub services: &'a mut dyn Services,
    /// Reinstall a saved agent wheel.
    pub reinstall_wheel: &'a mut dyn FnMut(&Path) -> Result<(), String>,
    /// What the node runs, read once its own files are back.
    pub placement: &'a dyn Fn() -> Placement,
    /// Flush every pending write to the disk.
    pub flush: &'a mut dyn FnMut(),
}

/// What [`roll_back`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RollbackReport {
    /// Binaries whose previous copy is back in place.
    pub restored: Vec<PathBuf>,
    /// Binaries the upgrade added, removed again.
    pub removed: Vec<PathBuf>,
    /// Paths that could not be restored, with the reason.
    pub failed: Vec<(PathBuf, String)>,
    /// Units moved onto the restored build.
    pub restarted: Vec<String>,
    /// Units whose restart failed.
    pub restart_failed: Vec<String>,
    /// Whether the previous agent package was reinstalled.
    pub wheel_restored: bool,
    /// Whether the previous systemd units were put back.
    pub units_restored: bool,
}

impl RollbackReport {
    /// Whether everything the upgrade changed is back and running.
    pub fn complete(&self) -> bool {
        self.failed.is_empty() && self.restart_failed.is_empty()
    }

    /// One operator-facing line naming what was and was not restored.
    pub fn summary(&self) -> String {
        let mut parts = vec![format!("restored {} binaries", self.restored.len())];
        if !self.removed.is_empty() {
            parts.push(format!("removed {} added", self.removed.len()));
        }
        if self.wheel_restored {
            parts.push("previous agent package reinstalled".to_string());
        }
        if self.units_restored {
            parts.push("previous systemd units restored".to_string());
        }
        if !self.failed.is_empty() {
            let failed: Vec<String> = self
                .failed
                .iter()
                .map(|(p, why)| format!("{} ({why})", p.display()))
                .collect();
            parts.push(format!("restore failed: {}", failed.join(", ")));
        }
        if !self.restarted.is_empty() {
            parts.push(format!("restarted {}", self.restarted.join(", ")));
        }
        if !self.restart_failed.is_empty() {
            parts.push(format!(
                "restart failed: {}",
                self.restart_failed.join(", ")
            ));
        }
        parts.join("; ")
    }
}

/// Roll the open transaction back on this host.
pub fn roll_back(tx: &mut Transaction) -> RollbackReport {
    roll_back_on(
        tx,
        &mut Node {
            unit_dirs: UNIT_DIRS.iter().map(PathBuf::from).collect(),
            venv_dir: PathBuf::from(env::VENV_DIR),
            services: &mut HostServices,
            reinstall_wheel: &mut reinstall_wheel,
            placement: &Placement::recorded,
            flush: &mut flush_node,
        },
    )
}

/// [`roll_back`] on an injected node. The transaction is closed when everything
/// is back, and otherwise stays open with what is left.
pub fn roll_back_on(tx: &mut Transaction, node: &mut Node<'_>) -> RollbackReport {
    let mut report = RollbackReport::default();
    let Some(journal) = tx.journal().cloned() else {
        return report;
    };
    let mut left = journal.clone();

    for dest in &journal.replaced {
        match link_over(&prev_sibling(dest), dest) {
            Ok(()) => {
                left.replaced.remove(dest);
                report.restored.push(dest.clone());
            }
            Err(e) => report.failed.push((dest.clone(), e.to_string())),
        }
    }
    for dest in &journal.created {
        match remove_if_present(dest) {
            Ok(()) => {
                left.created.remove(dest);
                report.removed.push(dest.clone());
            }
            Err(e) => report.failed.push((dest.clone(), e.to_string())),
        }
    }
    for file in &journal.files {
        match restore_file(file) {
            Ok(()) => left.files.retain(|f| f != file),
            Err(e) => report.failed.push((file.path.clone(), e)),
        }
    }
    if let Some(wheel) = &journal.wheel {
        crate::fault::point();
        match (node.reinstall_wheel)(wheel) {
            Ok(()) => {
                left.wheel = None;
                report.wheel_restored = true;
                if let Err(e) = tx.retain_wheel(wheel) {
                    tracing::warn!(error = %e, "the reinstalled agent wheel was not retained");
                }
            }
            Err(e) => report.failed.push((wheel.clone(), e)),
        }
    }
    let mut added_units = Vec::new();
    if let Some(snapshot) = &journal.units {
        added_units = units::absent_units(snapshot).unwrap_or_default();
        match units::restore_units(&node.unit_dirs[0], snapshot) {
            Ok(()) => {
                left.units = None;
                report.units_restored = true;
            }
            Err(e) => report.failed.push((snapshot.clone(), e.to_string())),
        }
        let _ = node.services.systemctl(&["daemon-reload"]);
    }
    crate::fault::point();

    let whole = journal.state == State::Restarting || journal.units.is_some();
    restart_services(tx, node, whole, added_units, &mut report);

    let ended = if report.complete() {
        tx.close(node.flush)
    } else {
        left.state = if report.restart_failed.is_empty() {
            State::Placing
        } else {
            State::Restarting
        };
        tx.keep(left)
    };
    if let Err(e) = ended {
        report
            .failed
            .push((PathBuf::from(transaction::JOURNAL), e.to_string()));
    }
    report
}

/// Move the services onto the restored files. `added` are the units only the
/// upgrade had: any still running is stopped with the rest.
fn restart_services(
    tx: &mut Transaction,
    node: &mut Node<'_>,
    whole: bool,
    mut added: Vec<String>,
    report: &mut RollbackReport,
) {
    let units = read_units(&node.unit_dirs);
    let mut candidates = units_running(&report.restored, &units);
    if report.wheel_restored {
        candidates.extend(units_under(&node.venv_dir, &units));
        candidates.sort();
        candidates.dedup();
    }
    let services = &mut *node.services;
    let mut answers =
        |verb: &str, unit: &str| -> bool { services.systemctl(&[verb, "--quiet", unit]).success() };
    candidates.retain(|u| answers("is-enabled", u) || answers("is-active", u));

    match restart_plan(candidates, &units, whole) {
        RestartPlan::Each(units) => {
            for unit in units {
                let res = services.systemctl(&["restart", "--no-block", &unit]);
                if res.success() {
                    report.restarted.push(unit);
                } else {
                    report.restart_failed.push(unit);
                }
            }
        }
        RestartPlan::Cycle { members } => {
            // Read before the stop, which takes every one of them down.
            let mut active =
                |u: &String| services.systemctl(&["is-active", "--quiet", u]).success();
            let running: Vec<String> = members.into_iter().filter(&mut active).collect();
            added.retain(&mut active);
            if let Err(e) = tx.restarting() {
                tracing::warn!(error = %e, "the rollback's restart is not in the journal");
            }
            let res = cycle::run(&(node.placement)(), &added, services);
            if res.success() {
                report.restarted.push(SUPERVISOR_UNIT.to_string());
                report.restarted.extend(running);
            } else {
                tracing::error!(stderr = %res.stderr.trim(), "the services did not come back");
                report.restart_failed.push(SUPERVISOR_UNIT.to_string());
            }
        }
    }
}

/// Put one config file back as it was, or remove it when it did not exist. The
/// node's config document goes through its own writer, which other processes
/// share; a file that already has the saved contents is left alone.
fn restore_file(file: &SavedFile) -> Result<(), String> {
    crate::fault::point();
    let Some(copy) = &file.copy else {
        return remove_if_present(&file.path).map_err(|e| e.to_string());
    };
    let body = std::fs::read(copy).map_err(|e| e.to_string())?;
    if std::fs::read(&file.path).is_ok_and(|now| now == body) {
        return Ok(());
    }
    if file.path.file_name() == Path::new(env::CONFIG_YAML).file_name() {
        return replace_config(&file.path, &body).map_err(|e| e.to_string());
    }
    match mode_of(copy) {
        Some(mode) => ados_protocol::sidecar::write_atomic(&file.path, &body, mode),
        None => ados_protocol::sidecar::write_durable(&file.path, &body),
    }
    .map_err(|e| e.to_string())
}

/// The permission bits of `path`.
#[cfg(unix)]
fn mode_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).ok()?.permissions().mode();
    Some(mode & 0o777)
}

#[cfg(not(unix))]
fn mode_of(_path: &Path) -> Option<u32> {
    None
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Reinstall a saved agent wheel into the agent venv, exactly as it was.
fn reinstall_wheel(wheel: &Path) -> Result<(), String> {
    let wheel = wheel.to_string_lossy().into_owned();
    let res = ados_term::exec::run(
        &crate::steps::venv_agent::venv_pip(),
        &["install", "--no-deps", "--force-reinstall", &wheel],
    );
    if res.success() {
        Ok(())
    } else {
        Err(format!("pip reinstall failed: {}", res.stderr.trim()))
    }
}

#[cfg(test)]
mod interrupted_tests;
#[cfg(test)]
mod tests;
