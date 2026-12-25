//! What the shipped unit files promise about each other, read from the files:
//! which units a stop, a restart or a crash of one unit carries along.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ados_protocol::units::{AGENT_TARGET, UNITS};

const SUPERVISOR: &str = "ados-supervisor.service";

/// The settings that hand a stop or restart of the unit they name on to the
/// unit that carries them. systemd's own `Restart=` goes the same way: it
/// queues a restart job, which reaches every dependent of the unit.
const PROPAGATES: [&str; 4] = ["PartOf=", "Requires=", "BindsTo=", "Requisite="];

fn unit_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/systemd")
}

/// Every shipped service with the units it is bound to.
fn bindings() -> BTreeMap<String, BTreeSet<String>> {
    UNITS
        .iter()
        .map(|u| {
            let body = std::fs::read_to_string(unit_dir().join(u.name)).unwrap();
            let bound = body
                .lines()
                .filter_map(|l| PROPAGATES.iter().find_map(|k| l.trim().strip_prefix(k)))
                .flat_map(str::split_whitespace)
                .map(str::to_string)
                .collect();
            (u.name.to_string(), bound)
        })
        .collect()
}

/// The units systemd stops or restarts along with `unit`.
fn carried_along(unit: &str) -> BTreeSet<String> {
    let bindings = bindings();
    let mut hit = BTreeSet::from([unit.to_string()]);
    loop {
        let more: Vec<String> = bindings
            .iter()
            .filter(|(name, bound)| !hit.contains(*name) && !bound.is_disjoint(&hit))
            .map(|(name, _)| name.clone())
            .collect();
        if more.is_empty() {
            hit.remove(unit);
            return hit;
        }
        hit.extend(more);
    }
}

/// A supervisor that crashed or missed its watchdog in flight took the
/// flight-controller link, the pilot, the radio and video down with it.
#[test]
fn a_supervisor_crash_carries_no_other_unit_along() {
    assert_eq!(carried_along(SUPERVISOR), BTreeSet::new());
}

#[test]
fn a_crash_of_a_flight_unit_stays_its_own() {
    for unit in [
        "ados-mavlink.service",
        "ados-pilot.service",
        "ados-wfb.service",
        "ados-radiod.service",
        "ados-video.service",
        "ados-control.service",
    ] {
        assert_eq!(carried_along(unit), BTreeSet::new(), "{unit}");
    }
}

#[test]
fn the_agent_target_carries_the_whole_agent() {
    let carried = carried_along(AGENT_TARGET);
    assert!(carried.contains(SUPERVISOR));
    for u in UNITS.iter().filter(|u| u.category.is_some()) {
        assert!(carried.contains(u.name), "{}", u.name);
    }
}

/// Booting, or a plain `systemctl start ados-supervisor`, brings the target up
/// too, and starting the target starts the agent.
#[test]
fn the_supervisor_and_the_target_pull_each_other_in() {
    let wants = |file: &str, unit: &str| {
        std::fs::read_to_string(unit_dir().join(file))
            .unwrap()
            .lines()
            .filter_map(|l| l.trim().strip_prefix("Wants="))
            .flat_map(str::split_whitespace)
            .any(|w| w == unit)
    };
    assert!(wants(SUPERVISOR, AGENT_TARGET));
    assert!(wants(AGENT_TARGET, SUPERVISOR));
}
