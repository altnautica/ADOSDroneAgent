//! The config writer against a document in a temp directory.

use super::*;
use std::os::unix::fs::PermissionsExt;

fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn set_tx_power(root: &mut Mapping) -> Result<(), String> {
    section_path(root, &["video", "wfb"]).insert(
        Yaml::String("tx_power_dbm".to_string()),
        Yaml::Number(10.into()),
    );
    Ok(())
}

#[test]
fn an_unparseable_document_is_never_written_over() {
    // A duplicate key the Python loader accepts but this parser rejects, and a
    // plain syntax error: both must leave the operator's bytes untouched.
    for original in [
        "agent:\n  name: rig\nvideo:\n  a: 1\nvideo:\n  b: 2\n",
        "agent: [unclosed\n",
        "- a list root\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(&cfg, original).unwrap();
        let err = update_config(&cfg, set_tx_power).unwrap_err();
        assert!(matches!(err, ConfigWriteError::Parse { .. }), "{err}");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original);
    }
}

#[test]
fn an_unreadable_document_is_never_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, b"agent:\n  name: \xff\xfe\n").unwrap();
    let err = update_config(&cfg, set_tx_power).unwrap_err();
    assert!(matches!(err, ConfigWriteError::Read { .. }), "{err}");
    assert_eq!(
        std::fs::read(&cfg).unwrap(),
        b"agent:\n  name: \xff\xfe\n".to_vec()
    );
}

#[test]
fn a_write_is_owner_only_whatever_the_file_had_and_whatever_the_umask() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "agent:\n  name: rig\n").unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
    update_config(&cfg, set_tx_power).unwrap();
    assert_eq!(mode_of(&cfg), 0o600);

    // A fresh document is created owner-only too.
    let fresh = dir.path().join("fresh.yaml");
    update_config(&fresh, set_tx_power).unwrap();
    assert_eq!(mode_of(&fresh), 0o600);
}

#[test]
fn a_write_merges_and_replaces_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(
        &cfg,
        "agent:\n  name: rig\nvideo:\n  wfb:\n    channel: 149\n",
    )
    .unwrap();
    let old_inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&cfg).unwrap().ino()
    };
    let out = update_config(&cfg, set_tx_power).unwrap();
    assert!(out.wrote);

    let doc: Yaml = serde_norway::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(doc["agent"]["name"], Yaml::String("rig".into()));
    assert_eq!(doc["video"]["wfb"]["channel"], Yaml::Number(149.into()));
    assert_eq!(doc["video"]["wfb"]["tx_power_dbm"], Yaml::Number(10.into()));
    // Replaced by rename, not rewritten in place, and no temp file is left.
    use std::os::unix::fs::MetadataExt;
    assert_ne!(std::fs::metadata(&cfg).unwrap().ino(), old_inode);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn an_absent_or_empty_document_starts_from_an_empty_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent.yaml");
    assert!(update_config(&absent, set_tx_power).unwrap().wrote);
    let empty = dir.path().join("empty.yaml");
    std::fs::write(&empty, "\n").unwrap();
    assert!(update_config(&empty, set_tx_power).unwrap().wrote);
}

#[test]
fn a_no_op_mutation_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    update_config(&cfg, set_tx_power).unwrap();
    let before = std::fs::metadata(&cfg).unwrap().modified().unwrap();
    let out = update_config(&cfg, set_tx_power).unwrap();
    assert!(!out.wrote);
    assert_eq!(std::fs::metadata(&cfg).unwrap().modified().unwrap(), before);
}

#[test]
fn a_refused_mutation_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "agent:\n  name: rig\n").unwrap();
    let err = update_config(&cfg, |root| {
        root.clear();
        Err::<(), _>("no".to_string())
    })
    .unwrap_err();
    assert_eq!(err, ConfigWriteError::Mutate("no".to_string()));
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "agent:\n  name: rig\n"
    );
}

#[test]
fn a_held_lock_refuses_the_write_after_the_bound() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "agent:\n  name: rig\n").unwrap();
    let holder = acquire_lock(&lock_path_for(&cfg), Duration::ZERO).unwrap();
    let err = locked(&cfg, Duration::from_millis(50), || Ok(())).unwrap_err();
    assert!(matches!(err, ConfigWriteError::Lock { .. }), "{err}");
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "agent:\n  name: rig\n"
    );
    drop(holder);
    assert!(update_config(&cfg, set_tx_power).unwrap().wrote);
}

#[test]
fn the_canonical_document_shares_the_node_lock() {
    assert_eq!(
        lock_path_for(&ados_protocol::paths::config_path()),
        config_lock_path()
    );
    assert_eq!(
        lock_path_for(Path::new("/tmp/x/config.yaml")),
        PathBuf::from("/tmp/x/config.yaml.lock")
    );
}

#[test]
fn concurrent_updates_all_land_and_keep_the_file_owner_only() {
    const WRITERS: usize = 6;
    const WRITES: usize = 5;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "agent:\n  name: rig\n").unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::thread::scope(|s| {
        for w in 0..WRITERS {
            let cfg = &cfg;
            s.spawn(move || {
                for n in 0..WRITES {
                    update_config(cfg, |root| {
                        section(root, &format!("writer{w}"))
                            .insert(format!("key{n}").into(), Yaml::from(n as u64));
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(mode_of(cfg), CONFIG_MODE);
                }
            });
        }
    });
    let doc: Yaml = serde_norway::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(doc["agent"]["name"], "rig");
    for w in 0..WRITERS {
        for n in 0..WRITES {
            assert_eq!(
                doc[format!("writer{w}")][format!("key{n}")].as_u64(),
                Some(n as u64),
                "writer {w} lost key {n}"
            );
        }
    }
}

#[test]
fn a_text_edit_keeps_comments_and_is_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "# mine\nagent:\n  name: rig\n").unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
    let edit = |text: Option<&str>| Ok(text.map(|t| t.replace("rig", "bench")));
    assert_eq!(update_config_text(&cfg, edit), Ok(true));
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "# mine\nagent:\n  name: bench\n"
    );
    assert_eq!(mode_of(&cfg), CONFIG_MODE);
    assert_eq!(update_config_text(&cfg, edit), Ok(false));
}

#[test]
fn a_text_edit_that_is_not_a_mapping_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    let original = "agent:\n  name: rig\n";
    std::fs::write(&cfg, original).unwrap();
    for bad in ["agent: [unclosed\n", "- a list root\n"] {
        let err = update_config_text(&cfg, |_| Ok(Some(bad.to_string()))).unwrap_err();
        assert!(matches!(err, ConfigWriteError::Parse { .. }), "{err}");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original);
    }
}

#[test]
fn a_saved_copy_replaces_a_corrupt_document_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "agent: [unclosed\n").unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
    replace_config(&cfg, b"# saved\nagent: {}\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "# saved\nagent: {}\n"
    );
    assert_eq!(mode_of(&cfg), CONFIG_MODE);
}
