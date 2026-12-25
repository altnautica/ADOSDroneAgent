//! Tests for deploying the unit files and pruning stale enable links.

use super::*;

#[cfg(unix)]
#[test]
fn stale_supervisor_links_survive_the_deploy_and_go_after_health() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dir = tmp.path().join("etc");
    let wants = dir.join("ados-supervisor.service.wants");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&wants).unwrap();
    std::fs::write(
        src.join("ados-video.service"),
        "[Unit]\nPartOf=ados.target\n",
    )
    .unwrap();
    std::fs::write(
        src.join("ados-plugin-host.service"),
        "[Unit]\nPartOf=ados.target\n[Install]\nWantedBy=ados-supervisor.service\n",
    )
    .unwrap();
    for unit in ["ados-video.service", "ados-plugin-host.service"] {
        std::os::unix::fs::symlink(dir.join(unit), wants.join(unit)).unwrap();
    }

    // The deploy runs before health: a failed run rolls back to a supervisor
    // that still relies on the links, so the deploy leaves every one.
    assert_eq!(deploy_units_in(&src, &dir).unwrap(), 2);
    assert!(wants.join("ados-video.service").symlink_metadata().is_ok());

    // Once health passed, the link of a unit no longer wanted goes.
    assert_eq!(prune_stale_supervisor_wants_in(&dir), 1);
    assert!(
        wants.join("ados-video.service").symlink_metadata().is_err(),
        "an upgraded node kept pulling the gated unit up with the supervisor"
    );
    assert!(wants
        .join("ados-plugin-host.service")
        .symlink_metadata()
        .is_ok());
    assert!(dir.join("ados-video.service").is_file());
}

#[test]
fn the_deploy_writes_the_agents_units_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, etc) = (tmp.path().join("src"), tmp.path().join("etc"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&etc).unwrap();
    let unit = "[Service]\nExecStart=/opt/ados/venv/bin/python -m ados\n";
    let shipped = ["ados-vision-hailo.service", "ados.slice", "ados.target"];
    for name in shipped {
        std::fs::write(src.join(name), unit).unwrap();
    }
    for name in ["other.service", "ados-notes.txt"] {
        std::fs::write(src.join(name), "x").unwrap();
    }

    assert_eq!(deploy_units_in(&src, &etc).unwrap(), shipped.len());
    let mut deployed: Vec<String> = std::fs::read_dir(&etc)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    deployed.sort();
    assert_eq!(deployed, shipped);
    let body = std::fs::read_to_string(etc.join("ados-vision-hailo.service")).unwrap();
    assert!(body.contains(&format!("{}/bin/python", env::VENV_DIR)));
}

/// The release ships the target every service hangs off, and the slice their
/// `Slice=` names, so both reach a node.
#[test]
fn the_agent_target_and_slice_ship() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/systemd");
    for name in [ados_protocol::units::AGENT_TARGET, "ados.slice"] {
        assert!(dir.join(name).is_file(), "{name} is not shipped");
        assert!(crate::cycle::is_agent_unit(name), "{name}");
    }
}

#[test]
fn deploy_units_errors_on_empty_source() {
    let src = tempfile::tempdir().unwrap();
    // Only a non-ados file present → no ados units → error.
    std::fs::write(src.path().join("unrelated.service"), "x").unwrap();
    let err = deploy_units(src.path()).unwrap_err();
    assert!(err.to_string().contains("no ados unit files"));
}
