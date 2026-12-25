//! Which units a rollback has to move onto the build it restored.

use std::path::{Path, PathBuf};

use ados_protocol::units::AGENT_TARGET;

use crate::cycle::SUPERVISOR_UNIT;

/// The systemd unit directories searched for the units that run a binary. The
/// first is the one the install deploys to.
pub const UNIT_DIRS: [&str; 3] = [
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
    units_whose_program(units, |program| dests.iter().any(|d| d == program))
}

/// The units whose main process is a program under `dir` (pure), by the same
/// reading of `ExecStart=`.
pub fn units_under(dir: &Path, units: &[(String, String)]) -> Vec<String> {
    units_whose_program(units, |program| program.starts_with(dir))
}

fn units_whose_program(units: &[(String, String)], matches: impl Fn(&Path) -> bool) -> Vec<String> {
    let mut out: Vec<String> = units
        .iter()
        .filter(|(_, body)| {
            body.lines().any(|line| {
                let Some(cmd) = line.trim().strip_prefix("ExecStart=") else {
                    return false;
                };
                let cmd = cmd.trim_start_matches(['-', '+', '!', '@', ':']);
                let program = cmd.split_whitespace().next().unwrap_or("");
                matches(Path::new(program))
            })
        })
        .map(|(name, _)| name.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Every `*.service` and `*.target` file in `dirs`, as `(name, body)`. A name
/// found in an earlier directory shadows the same name in a later one, matching
/// systemd's own precedence (`/etc` over the vendor directories).
pub fn read_units(dirs: &[PathBuf]) -> Vec<(String, String)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let unit = name.ends_with(".service") || name.ends_with(".target");
            if !unit || !seen.insert(name.clone()) {
                continue;
            }
            if let Ok(body) = std::fs::read_to_string(entry.path()) {
                out.push((name, body));
            }
        }
    }
    out
}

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

/// How a rollback moves the services onto the restored build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartPlan {
    /// Restart each of these on its own.
    Each(Vec<String>),
    /// Cycle every service ([`crate::cycle`]). `members` are the units that go
    /// down and come back with it, as the restored unit files say.
    Cycle {
        /// The units `PartOf=` the agent target or the supervisor (sorted).
        members: Vec<String>,
    },
}

/// Plan the restart of `candidates`, the units that run a restored program
/// (pure). `whole` asks for a cycle whatever the candidates are: the services
/// were already stopped, or their unit files changed.
///
/// The supervisor among the candidates means a cycle too. It has to be the last
/// to stop and the one that starts the rest, or it restarts on the way what the
/// rollback is stopping. The members come from both parents, because the
/// restored units may be a release that hung them off the supervisor.
pub fn restart_plan(
    candidates: Vec<String>,
    units: &[(String, String)],
    whole: bool,
) -> RestartPlan {
    if !whole && !candidates.iter().any(|u| u == SUPERVISOR_UNIT) {
        return RestartPlan::Each(candidates);
    }
    let mut members = part_of(AGENT_TARGET, units);
    members.extend(part_of(SUPERVISOR_UNIT, units));
    members.retain(|u| u != SUPERVISOR_UNIT);
    members.sort();
    members.dedup();
    RestartPlan::Cycle { members }
}
