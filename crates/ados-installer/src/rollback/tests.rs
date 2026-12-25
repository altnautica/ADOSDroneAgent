//! Tests for finding, planning and restoring what a rollback touches.

use super::restart::part_of;
use super::*;
use ados_protocol::units::AGENT_TARGET;

/// Every shipped unit file, read from the repo's `data/systemd/`.
fn shipped_units() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/systemd");
    let units = read_units(&[dir]);
    assert!(!units.is_empty(), "no shipped unit files");
    units
}

fn unit(name: &str, body: &str) -> (String, String) {
    (name.to_string(), body.to_string())
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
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
    // The agent package's own services run out of the virtualenv.
    let venv = units_under(Path::new(env::VENV_DIR), &units);
    assert!(
        venv.contains(&"ados-vision-hailo.service".to_string()),
        "{venv:?}"
    );
    assert!(!venv.contains(&"ados-video.service".to_string()));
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
fn only_units_whose_main_process_is_a_restored_binary_restart() {
    let dests = vec![
        PathBuf::from("/opt/ados/bin/ados-display"),
        PathBuf::from("/usr/local/bin/mediamtx"),
    ];
    let units = vec![
        unit(
            "ados-display.service",
            "[Service]\nExecStart=/opt/ados/bin/ados-display --serve\n",
        ),
        unit(
            "ados-display-probe.service",
            "[Service]\nExecStart=/opt/ados/bin/ados-display-probe\n",
        ),
        unit(
            "ados-mediamtx.service",
            "[Service]\nExecStart=-/usr/local/bin/mediamtx /etc/ados/mediamtx.yml\n",
        ),
        unit(
            "ados-plugin-x.service",
            "[Service]\nExecStartPre=+/opt/ados/bin/ados-display x\nExecStart=/opt/x\n",
        ),
    ];
    assert_eq!(
        units_running(&dests, &units),
        names(&["ados-display.service", "ados-mediamtx.service"])
    );
}

#[test]
fn part_of_reads_every_listed_parent() {
    let units = vec![
        unit("a.service", "[Unit]\nPartOf=ados.target\n"),
        unit("b.service", "[Unit]\nPartOf=x.service ados.target\n"),
        unit("c.service", "[Unit]\nPartOf=x.service\n"),
        unit("d.service", "[Unit]\nWantedBy=ados.target\n"),
    ];
    assert_eq!(
        part_of(AGENT_TARGET, &units),
        names(&["a.service", "b.service"])
    );
}

/// A service outside the target would keep running its old binary through an
/// upgrade, and one that hangs off the supervisor would go down with it.
#[test]
fn shipped_services_are_part_of_the_target_and_not_of_the_supervisor() {
    let units = shipped_units();
    let members = part_of(AGENT_TARGET, &units);
    for u in [
        SUPERVISOR_UNIT,
        "ados-mavlink.service",
        "ados-crsf.service",
        "ados-video.service",
        "ados-vision.service",
    ] {
        assert!(members.iter().any(|c| c == u), "{u} is outside the target");
    }
    assert_eq!(part_of(SUPERVISOR_UNIT, &units), Vec::<String>::new());
}

#[test]
fn the_supervisor_among_the_restored_units_cycles_every_member() {
    // One node on units of the target, one on a release whose units hang off
    // the supervisor.
    for parent in [AGENT_TARGET, SUPERVISOR_UNIT] {
        let part = format!("[Unit]\nPartOf={parent}\n");
        let units = vec![
            unit("ados-supervisor.service", &part),
            unit("ados-crsf.service", &part),
            unit("ados-video.service", &part),
            unit("ados-other.service", "[Unit]\n"),
        ];
        let cycle = RestartPlan::Cycle {
            members: names(&["ados-crsf.service", "ados-video.service"]),
        };
        let with_supervisor = names(&["ados-crsf.service", SUPERVISOR_UNIT]);
        assert_eq!(restart_plan(with_supervisor, &units, false), cycle);

        // Without it only what runs a restored binary restarts, unless the
        // services were already taken down.
        let one = names(&["ados-crsf.service"]);
        assert_eq!(
            restart_plan(one.clone(), &units, false),
            RestartPlan::Each(one.clone())
        );
        assert_eq!(restart_plan(one, &units, true), cycle);
        assert_eq!(restart_plan(Vec::new(), &units, true), cycle);
    }
}

#[test]
fn a_restore_can_be_repeated_and_never_leaves_a_hole() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("ados-video");
    let prev = prev_sibling(&dest);
    std::fs::write(&prev, b"old").unwrap();
    // The upgrade was killed before, or after, the swap.
    for now in [&b"new"[..], b"old"] {
        std::fs::write(&dest, now).unwrap();
        for _ in 0..2 {
            link_over(&prev, &dest).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), b"old");
            assert_eq!(std::fs::read(&prev).unwrap(), b"old");
        }
        std::fs::remove_file(&dest).unwrap();
    }
    std::fs::write(&dest, b"current").unwrap();
    assert!(link_over(&dir.path().join("absent"), &dest).is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"current");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}
