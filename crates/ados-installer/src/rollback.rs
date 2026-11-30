//! Restore the previously-installed service binaries after a failed install.
//!
//! Every binary placement retains the outgoing copy as `<dest>.prev`
//! (see [`crate::steps::fetch_binaries::prev_sibling`]), and the fetch step
//! records each destination it replaced in this run. When a required step
//! fails after that, the installer calls [`roll_back`]: it swaps every replaced
//! binary back and restarts the units that run them, then exits non-zero. A
//! half-applied upgrade therefore leaves the node on the binaries it was
//! running before, not on a mix of new binaries and old units or config.
//!
//! It also restores the agent wheel and config snapshots this run took (see
//! [`snapshots`]): the wheel of the version the run replaced is reinstalled and
//! `/etc/ados/config.yaml` goes back to its pre-migration copy, before the units
//! restart. The systemd units go back to their pre-run state too (see
//! [`units`]), then systemd reloads. Only what THIS run replaced is
//! touched: a `.prev` left by an earlier upgrade of a binary this run did not
//! replace is not restored, and a snapshot record from another run is ignored.

pub mod snapshots;
pub mod units;

use std::path::{Path, PathBuf};

use crate::steps::fetch_binaries::prev_sibling;
use snapshots::{read_run_snapshots, reinstall_wheel, restore_snapshots, RUN_RECORD};

/// What a rollback would do to one binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotPlan {
    /// A retained copy exists and would be restored.
    Restore { dest: PathBuf, prev: PathBuf },
    /// No retained copy: this binary has only ever been installed once, or its
    /// retention failed. Reported rather than skipped silently, because "some
    /// of your services rolled back" is something the operator must know.
    NoPrevious { dest: PathBuf },
}

/// Decide, per binary, what a rollback can do. Pure apart from the existence
/// checks, so the reporting is testable without touching a real install.
pub fn plan_for(dests: &[PathBuf]) -> Vec<SlotPlan> {
    dests
        .iter()
        .map(|dest| {
            let prev = prev_sibling(dest);
            if prev.exists() {
                SlotPlan::Restore {
                    dest: dest.clone(),
                    prev,
                }
            } else {
                SlotPlan::NoPrevious { dest: dest.clone() }
            }
        })
        .collect()
}

/// The systemd unit directories searched for the units that run a binary.
pub const UNIT_DIRS: &[&str] = &[
    "/etc/systemd/system",
    "/lib/systemd/system",
    "/usr/lib/systemd/system",
];

/// The units whose main process is one of `dests` (pure).
///
/// `units` is `(unit name, unit file body)`. A unit matches when an
/// `ExecStart=` line runs a destination path as its command (optionally behind
/// systemd's `-`/`+`/`!`/`@`/`:` prefixes). `ExecStartPre=` helpers are not
/// main processes and do not count, and a path that is only a prefix of the
/// command (`ados-display` vs `ados-display-probe`) does not match.
pub fn units_running(dests: &[PathBuf], units: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = units
        .iter()
        .filter(|(_, body)| {
            body.lines().any(|line| {
                let Some(cmd) = line.trim().strip_prefix("ExecStart=") else {
                    return false;
                };
                let cmd = cmd.trim_start_matches(['-', '+', '!', '@', ':']);
                let program = cmd.split_whitespace().next().unwrap_or("");
                dests.iter().any(|d| Path::new(program) == d.as_path())
            })
        })
        .map(|(name, _)| name.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Every `*.service` file in `dirs`, as `(name, body)`. A name found in an
/// earlier directory shadows the same name in a later one, matching systemd's
/// own precedence (`/etc` over the vendor directories).
fn read_units(dirs: &[&str]) -> Vec<(String, String)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".service") || !seen.insert(name.clone()) {
                continue;
            }
            if let Ok(body) = std::fs::read_to_string(entry.path()) {
                out.push((name, body));
            }
        }
    }
    out
}

/// The supervisor's unit. Every gated service is `PartOf=` it, so restarting it
/// restarts each of them that is running.
pub const SUPERVISOR_UNIT: &str = "ados-supervisor.service";

/// The units whose `PartOf=` names `parent` (pure; sorted).
pub fn part_of(parent: &str, units: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = units
        .iter()
        .filter(|(_, body)| {
            body.lines().any(|line| {
                line.trim()
                    .strip_prefix("PartOf=")
                    .is_some_and(|v| v.split_whitespace().any(|u| u == parent))
            })
        })
        .map(|(name, _)| name.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// How a rollback restarts the units that run restored binaries.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestartPlan {
    /// Restarted one at a time, in this order. The supervisor, when present,
    /// is last, so no later `is-active` read or restart races its `PartOf=`
    /// propagation.
    pub direct: Vec<String>,
    /// The supervisor's running `PartOf=` children: its restart restarts them,
    /// so they are reported as restarted without a restart of their own.
    pub with_supervisor: Vec<String>,
    /// The candidates left to the supervisor's restart (its `PartOf=`
    /// children). Named as failed if the supervisor's restart fails.
    pub riding: Vec<String>,
}

/// Order the restart of `candidates` (pure apart from `is_active`, read before
/// any restart is issued). Without the supervisor among them every candidate
/// restarts on its own. With it, its `PartOf=` children are not restarted
/// separately (that restarted each twice), and every child running now is
/// reported, restored binary or not, because the supervisor's restart cycles it.
pub fn restart_plan(
    candidates: &[String],
    units: &[(String, String)],
    is_active: impl Fn(&str) -> bool,
) -> RestartPlan {
    if !candidates.iter().any(|u| u == SUPERVISOR_UNIT) {
        return RestartPlan {
            direct: candidates.to_vec(),
            ..RestartPlan::default()
        };
    }
    let children = part_of(SUPERVISOR_UNIT, units);
    let (riding, mut direct): (Vec<String>, Vec<String>) = candidates
        .iter()
        .filter(|u| *u != SUPERVISOR_UNIT)
        .cloned()
        .partition(|u| children.contains(u));
    direct.push(SUPERVISOR_UNIT.to_string());
    let with_supervisor = children.into_iter().filter(|u| is_active(u)).collect();
    RestartPlan {
        direct,
        with_supervisor,
        riding,
    }
}

/// What [`roll_back`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RollbackReport {
    /// Destinations whose retained copy is back in place.
    pub restored: Vec<PathBuf>,
    /// Destinations that had no retained copy and still hold the new binary.
    pub no_previous: Vec<PathBuf>,
    /// Destinations whose restore failed, with the reason.
    pub failed: Vec<(PathBuf, String)>,
    /// Units restarted onto the restored binaries, including the supervisor's
    /// `PartOf=` children its restart cycled.
    pub restarted: Vec<String>,
    /// Units whose restart failed.
    pub restart_failed: Vec<String>,
    /// The agent wheel reinstalled from this run's snapshot.
    pub wheel_restored: Option<PathBuf>,
    /// The pre-migration config copy put back.
    pub config_restored: Option<PathBuf>,
    /// The systemd unit snapshot put back.
    pub units_restored: Option<PathBuf>,
}

impl RollbackReport {
    /// One operator-facing line naming what was and was not restored.
    pub fn summary(&self) -> String {
        let names = |v: &[PathBuf]| {
            v.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut parts = vec![format!("restored {}", self.restored.len())];
        if !self.no_previous.is_empty() {
            parts.push(format!("no previous copy: {}", names(&self.no_previous)));
        }
        if !self.failed.is_empty() {
            let failed: Vec<PathBuf> = self.failed.iter().map(|(p, _)| p.clone()).collect();
            parts.push(format!("restore failed: {}", names(&failed)));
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
        if let Some(w) = &self.wheel_restored {
            parts.push(format!("agent wheel restored from {}", w.display()));
        }
        if let Some(c) = &self.config_restored {
            parts.push(format!("config restored from {}", c.display()));
        }
        if let Some(u) = &self.units_restored {
            parts.push(format!("systemd units restored from {}", u.display()));
        }
        parts.join("; ")
    }
}

/// Swap every binary in `replaced` back to its retained copy (pure apart from
/// the filesystem): no unit is touched.
pub fn restore_replaced(replaced: &[PathBuf]) -> RollbackReport {
    let mut unique: Vec<PathBuf> = replaced.to_vec();
    unique.sort();
    unique.dedup();
    let mut report = RollbackReport::default();
    for slot in plan_for(&unique) {
        match slot {
            SlotPlan::Restore { dest, prev } => match restore_one(&dest, &prev) {
                Ok(()) => report.restored.push(dest),
                Err(e) => report.failed.push((dest, e.to_string())),
            },
            SlotPlan::NoPrevious { dest } => report.no_previous.push(dest),
        }
    }
    report
}

/// Roll back a failed install: restore every binary this run replaced, the
/// agent wheel and config snapshots and the systemd units it changed, then
/// restart the enabled or active units that run the restored binaries
/// ([`restart_plan`] orders them).
pub fn roll_back(replaced: &[PathBuf]) -> RollbackReport {
    let mut report = restore_replaced(replaced);
    let snaps = read_run_snapshots(Path::new(RUN_RECORD));
    let restored = restore_snapshots(&snaps, Path::new(crate::env::CONFIG_YAML), reinstall_wheel);
    report.wheel_restored = restored.wheel;
    report.config_restored = restored.config;
    report.failed.extend(restored.failed);
    if let Some(snap) = &snaps.units {
        match units::restore_units(Path::new(UNIT_DIRS[0]), snap) {
            Ok(()) => report.units_restored = Some(snap.clone()),
            Err(e) => report.failed.push((snap.clone(), e.to_string())),
        }
        let _ = ados_term::exec::run("systemctl", &["daemon-reload"]);
    }
    let is_active =
        |unit: &str| ados_term::exec::run_ok("systemctl", &["is-active", "--quiet", unit]);
    let units = read_units(UNIT_DIRS);
    let candidates: Vec<String> = units_running(&report.restored, &units)
        .into_iter()
        .filter(|unit| {
            ados_term::exec::run_ok("systemctl", &["is-enabled", "--quiet", unit])
                || is_active(unit)
        })
        .collect();
    let plan = restart_plan(&candidates, &units, is_active);
    for unit in plan.direct {
        let ok = ados_term::exec::run_ok("systemctl", &["restart", "--no-block", &unit]);
        let supervisor = unit == SUPERVISOR_UNIT;
        if ok {
            report.restarted.push(unit);
            if supervisor {
                report
                    .restarted
                    .extend(plan.with_supervisor.iter().cloned());
            }
        } else {
            report.restart_failed.push(unit);
            if supervisor {
                report.restart_failed.extend(plan.riding.iter().cloned());
            }
        }
    }
    report
}

/// Swap one retained copy back into place.
///
/// The current binary is moved to a scratch name first rather than deleted, so
/// a failure part-way leaves something executable at `dest` instead of a hole.
/// The scratch copy then becomes the new `.prev`, which makes the operation its
/// own inverse: rolling back twice returns to where you started, rather than
/// stranding the operator one version deep with no way forward.
pub fn restore_one(dest: &Path, prev: &Path) -> std::io::Result<()> {
    let scratch = {
        let mut s = dest.as_os_str().to_owned();
        s.push(".rollback-scratch");
        PathBuf::from(s)
    };
    let _ = std::fs::remove_file(&scratch);
    if dest.exists() {
        std::fs::rename(dest, &scratch)?;
    }
    if let Err(e) = std::fs::rename(prev, dest) {
        // Put the current binary back; a failed rollback must not leave the
        // destination empty.
        if scratch.exists() {
            let _ = std::fs::rename(&scratch, dest);
        }
        return Err(e);
    }
    if scratch.exists() {
        let _ = std::fs::rename(&scratch, prev_sibling(dest));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        (dir, d)
    }

    #[test]
    fn a_binary_with_no_retained_copy_is_reported_not_skipped() {
        let (_dir, d) = tmp();
        let dest = d.join("ados-video");
        std::fs::write(&dest, b"current").unwrap();

        let plan = plan_for(std::slice::from_ref(&dest));
        assert_eq!(plan, vec![SlotPlan::NoPrevious { dest }]);
    }

    #[test]
    fn a_retained_copy_is_planned_for_restore() {
        let (_dir, d) = tmp();
        let dest = d.join("ados-video");
        std::fs::write(&dest, b"new").unwrap();
        std::fs::write(prev_sibling(&dest), b"old").unwrap();

        match &plan_for(std::slice::from_ref(&dest))[0] {
            SlotPlan::Restore { dest: p, .. } => assert_eq!(p, &dest),
            other => panic!("expected a restore, got {other:?}"),
        }
    }

    /// Every shipped unit file, read from the repo's `data/systemd/`.
    fn shipped_units() -> Vec<(String, String)> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/systemd");
        let units = read_units(&[dir]);
        assert!(!units.is_empty(), "no unit files under {dir}");
        units
    }

    #[test]
    fn shipped_units_resolve_to_the_binary_they_run() {
        let units = shipped_units();
        for bin in ["ados-supervisor", "ados-crsf", "ados-video"] {
            let dest = PathBuf::from(format!("/opt/ados/bin/{bin}"));
            assert_eq!(
                units_running(&[dest], &units),
                vec![format!("{bin}.service")],
                "rollback must find the unit running {bin}"
            );
        }
    }

    #[test]
    fn no_shipped_unit_wraps_its_main_process_in_a_shell() {
        for (name, body) in shipped_units() {
            for line in body.lines() {
                let Some(cmd) = line.trim().strip_prefix("ExecStart=") else {
                    continue;
                };
                let runs_ados_bin = cmd.contains("/opt/ados/bin/");
                let shell = cmd.starts_with("/bin/sh ") || cmd.starts_with("/bin/bash ");
                assert!(
                    !(runs_ados_bin && shell),
                    "{name}: ExecStart hides an /opt/ados binary behind a shell"
                );
            }
        }
    }

    /// A unit whose binary may be absent (best-effort, or another profile's)
    /// must skip on `ConditionFileIsExecutable=` rather than exit 203/EXEC
    /// every RestartSec: a drone switched to a ground station crash-looped
    /// every ground-station unit on the bench (2026-11-28). The MAVLink router
    /// is Hard-gated (its absence fails the install health gate) and the power
    /// script ships with the units, so neither carries the condition.
    #[test]
    fn every_unit_running_an_optional_binary_skips_when_it_is_absent() {
        const ALWAYS_PRESENT: &[&str] = &["ados-mavlink.service", "ados-power.service"];
        for (name, body) in shipped_units() {
            let Some(program) = body.lines().find_map(|l| {
                let cmd = l.trim().strip_prefix("ExecStart=")?;
                let program = cmd
                    .trim_start_matches(['-', '+', '!', '@', ':'])
                    .split_whitespace()
                    .next()?;
                program
                    .starts_with("/opt/ados/bin/")
                    .then(|| program.to_string())
            }) else {
                continue;
            };
            if ALWAYS_PRESENT.contains(&name.as_str()) {
                continue;
            }
            let condition = format!("ConditionFileIsExecutable={program}");
            assert!(
                body.lines().any(|l| l.trim() == condition),
                "{name}: runs {program} without {condition}"
            );
        }
    }

    #[test]
    fn restore_swaps_and_is_its_own_inverse() {
        let (_dir, d) = tmp();
        let dest = d.join("ados-video");
        std::fs::write(&dest, b"new").unwrap();
        std::fs::write(prev_sibling(&dest), b"old").unwrap();

        restore_one(&dest, &prev_sibling(&dest)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(
            std::fs::read(prev_sibling(&dest)).unwrap(),
            b"new",
            "the replaced binary becomes the new retained copy"
        );

        // Rolling back again returns to where we started, so an operator who
        // rolls back by mistake is not stranded one version deep.
        restore_one(&dest, &prev_sibling(&dest)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert_eq!(std::fs::read(prev_sibling(&dest)).unwrap(), b"old");
    }

    #[test]
    fn a_failed_restore_leaves_something_executable_at_dest() {
        let (_dir, d) = tmp();
        let dest = d.join("ados-video");
        std::fs::write(&dest, b"current").unwrap();
        // A retained path that does not exist: the rename will fail.
        let missing = d.join("ados-video.absent");

        assert!(restore_one(&dest, &missing).is_err());
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"current",
            "a failed rollback must not leave the destination empty"
        );
    }

    #[test]
    fn a_failed_run_restores_only_what_it_replaced() {
        let (_dir, d) = tmp();
        let video = d.join("ados-video");
        std::fs::write(&video, b"new video").unwrap();
        std::fs::write(prev_sibling(&video), b"old video").unwrap();
        let cloud = d.join("ados-cloud");
        std::fs::write(&cloud, b"first cloud").unwrap();
        // A binary this run did not replace keeps its stale `.prev` untouched.
        let radio = d.join("ados-radio");
        std::fs::write(&radio, b"current radio").unwrap();
        std::fs::write(prev_sibling(&radio), b"older radio").unwrap();

        let report = restore_replaced(&[video.clone(), cloud.clone(), video.clone()]);
        assert_eq!(report.restored, vec![video.clone()]);
        assert_eq!(report.no_previous, vec![cloud.clone()]);
        assert!(report.failed.is_empty());
        assert_eq!(std::fs::read(&video).unwrap(), b"old video");
        assert_eq!(std::fs::read(&cloud).unwrap(), b"first cloud");
        assert_eq!(std::fs::read(&radio).unwrap(), b"current radio");
    }

    #[test]
    fn only_units_whose_main_process_is_a_restored_binary_restart() {
        let dests = vec![
            PathBuf::from("/opt/ados/bin/ados-display"),
            PathBuf::from("/usr/local/bin/mediamtx"),
        ];
        let units = vec![
            (
                "ados-display.service".to_string(),
                "[Service]\nExecStart=/opt/ados/bin/ados-display --serve\n".to_string(),
            ),
            (
                "ados-display-probe.service".to_string(),
                "[Service]\nExecStart=/opt/ados/bin/ados-display-probe\n".to_string(),
            ),
            (
                "ados-mediamtx.service".to_string(),
                "[Service]\nExecStart=-/usr/local/bin/mediamtx /etc/ados/mediamtx.yml\n"
                    .to_string(),
            ),
            (
                "ados-plugin-x.service".to_string(),
                "[Service]\nExecStartPre=+/opt/ados/bin/ados-display x\nExecStart=/opt/x\n"
                    .to_string(),
            ),
        ];
        assert_eq!(
            units_running(&dests, &units),
            vec![
                "ados-display.service".to_string(),
                "ados-mediamtx.service".to_string()
            ]
        );
    }

    fn unit(name: &str, body: &str) -> (String, String) {
        (name.to_string(), body.to_string())
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_supervisor_constant_names_its_unit() {
        assert_eq!(
            SUPERVISOR_UNIT,
            format!("{}.service", crate::env::SERVICE_NAME)
        );
    }

    #[test]
    fn part_of_reads_every_listed_parent() {
        let units = vec![
            unit("a.service", "[Unit]\nPartOf=ados-supervisor.service\n"),
            unit(
                "b.service",
                "[Unit]\nPartOf=x.service ados-supervisor.service\n",
            ),
            unit("c.service", "[Unit]\nPartOf=x.service\n"),
            unit("d.service", "[Unit]\nWantedBy=ados-supervisor.service\n"),
        ];
        assert_eq!(
            part_of(SUPERVISOR_UNIT, &units),
            names(&["a.service", "b.service"])
        );
    }

    #[test]
    fn shipped_gated_units_are_part_of_the_supervisor() {
        let children = part_of(SUPERVISOR_UNIT, &shipped_units());
        for u in [
            "ados-crsf.service",
            "ados-video.service",
            "ados-vision.service",
        ] {
            assert!(
                children.iter().any(|c| c == u),
                "{u} must be PartOf the supervisor"
            );
        }
        assert!(!children.iter().any(|c| c == SUPERVISOR_UNIT));
    }

    /// The bench rollback of 2026-11-28: the supervisor among the candidates
    /// restarted crsf twice and skipped video and vision as inactive because
    /// its own restart had just stopped them.
    #[test]
    fn the_supervisor_restarts_last_and_carries_its_children() {
        let sup = "[Service]\nExecStart=/opt/ados/bin/ados-supervisor\n";
        let child = "[Unit]\nPartOf=ados-supervisor.service\n";
        let units = vec![
            unit("ados-supervisor.service", sup),
            unit("ados-crsf.service", child),
            unit("ados-video.service", child),
            unit("ados-lora.service", child),
            unit(
                "ados-clock.service",
                "[Service]\nExecStart=/opt/ados/bin/ados-clock\n",
            ),
        ];
        let candidates = names(&[
            "ados-clock.service",
            "ados-crsf.service",
            "ados-lora.service",
            "ados-supervisor.service",
        ]);
        // lora is enabled but not running; video runs but its binary was not
        // restored.
        let active = |u: &str| u != "ados-lora.service";
        let plan = restart_plan(&candidates, &units, active);
        assert_eq!(
            plan.direct,
            names(&["ados-clock.service", "ados-supervisor.service"]),
            "no PartOf child restarts on its own, and the supervisor goes last"
        );
        assert_eq!(
            plan.with_supervisor,
            names(&["ados-crsf.service", "ados-video.service"]),
            "every running child is reported, restored binary or not"
        );
        assert_eq!(
            plan.riding,
            names(&["ados-crsf.service", "ados-lora.service"])
        );
    }

    #[test]
    fn without_the_supervisor_every_candidate_restarts_on_its_own() {
        let units = vec![
            unit(
                "ados-crsf.service",
                "[Unit]\nPartOf=ados-supervisor.service\n",
            ),
            unit("ados-clock.service", "[Service]\n"),
        ];
        let candidates = names(&["ados-clock.service", "ados-crsf.service"]);
        let plan = restart_plan(&candidates, &units, |_| true);
        assert_eq!(plan.direct, candidates);
        assert!(plan.with_supervisor.is_empty() && plan.riding.is_empty());
    }
}
