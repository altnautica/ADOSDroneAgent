//! What the `swarm:` block of a config file reads as.

use super::*;

fn write(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

#[test]
fn a_missing_file_or_block_is_the_default_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        load_swarm_config(&dir.path().join("absent.yaml")),
        SwarmControlConfig::default()
    );
    let p = write(
        dir.path(),
        "other.yaml",
        "video:\n  wfb:\n    channel: 149\n",
    );
    assert_eq!(load_swarm_config(&p), SwarmControlConfig::default());
}

#[test]
fn the_block_is_read_verbatim() {
    use ados_swarm::{FormationName, SwarmMode};
    let dir = tempfile::tempdir().unwrap();
    let p = write(
        dir.path(),
        "swarm.yaml",
        "swarm:\n  enabled: true\n  mode: formation\n  experimental_motion: true\n  default_formation: wedge\n  default_spacing: 15\n  flock:\n    cohesion: 25\n    alignment: 90\n    separation_gain: 200\n    radius_m: 45\n    neighbors: 3\n  separation:\n    radius_m: 12\n    hard_m: 5\n  tasks:\n    enabled: true\n",
    );
    let c = load_swarm_config(&p);
    assert!(c.enabled);
    assert_eq!(c.swarm_mode(), SwarmMode::Formation);
    assert_eq!(c.formation_name(), FormationName::Wedge);
    assert_eq!(c.spacing_m(), 15.0);
    assert!(c.tasks.enabled);
    let f = c.flock_tuning();
    assert!((f.cohesion - 0.25).abs() < 1e-12);
    assert!((f.alignment - 0.90).abs() < 1e-12);
    assert!((f.separation.gain - 2.0).abs() < 1e-12);
    assert_eq!(f.radius_m, 45.0);
    assert_eq!(f.neighbors, 3);
    assert_eq!(f.separation.radius_m, 12.0);
    assert_eq!(f.separation.hard_m, 5.0);
}

#[test]
fn a_partial_block_keeps_the_other_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(
        dir.path(),
        "partial.yaml",
        "swarm:\n  flock:\n    cohesion: 5\n",
    );
    let c = load_swarm_config(&p);
    assert_eq!(c.flock.cohesion, 5);
    assert_eq!(c.flock.alignment, 60, "untouched sibling keeps its default");
    assert_eq!(c.separation.hard_m, 4);
    assert_eq!(c.mode, "hold");
}

#[test]
fn a_malformed_block_degrades_to_defaults_rather_than_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(
        dir.path(),
        "bad.yaml",
        "swarm:\n  flock:\n    cohesion: not-a-number\n",
    );
    assert_eq!(load_swarm_config(&p), SwarmControlConfig::default());
}

#[test]
fn a_ground_station_slot_disqualifies_the_layer() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    // Enabled, but no drone slot: slot 0 is the ground station.
    std::fs::write(&cfg, "swarm:\n  enabled: true\n").unwrap();
    assert!(!eligible(&load_swarm_config(&cfg)));
    // With a slot assigned it is eligible.
    std::fs::write(
        &cfg,
        "swarm:\n  enabled: true\nvideo:\n  wfb:\n    fleet_slot: 4\n",
    )
    .unwrap();
    assert!(eligible(&load_swarm_config(&cfg)));
}
