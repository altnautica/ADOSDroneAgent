//! Install trees a crash left half-swapped.

use super::*;

const ID: &str = "com.example.thermal";

fn controller(dir: &Path) -> PluginSupervisor {
    PluginSupervisor::new(paths_in(dir), false, None, "0.48.11")
        .with_backend(Arc::new(RecordingBackend::default()))
}

/// 1.0.0 installed, its tree moved aside as a swap in progress leaves it.
/// Returns the install tree's path and the retired one's.
fn mid_swap(dir: &Path) -> (PathBuf, PathBuf) {
    controller(dir)
        .install_contents(
            parse_archive_bytes(thermal_at("1.0.0")).unwrap(),
            Path::new("/tmp/thermal.adosplug"),
        )
        .unwrap();
    let target = dir.join("plugins").join(ID);
    let retired = dir.join(format!("plugins/.{ID}.retired"));
    std::fs::rename(&target, &retired).unwrap();
    (target, retired)
}

fn assert_restored(dir: &Path, target: &Path, retired: &Path) {
    let mut fresh = controller(dir);
    fresh.discover().unwrap();
    assert!(!retired.exists());
    let manifest = std::fs::read_to_string(target.join(MANIFEST_FILENAME)).unwrap();
    assert!(manifest.contains("version: 1.0.0"), "{manifest}");
    fresh.enable(ID).unwrap();
    assert_eq!(
        fresh.find_install(ID).unwrap().status,
        PluginStatus::Running
    );
}

#[test]
fn a_crash_between_the_renames_restores_the_retired_tree() {
    let dir = tempfile::tempdir().unwrap();
    let (target, retired) = mid_swap(dir.path());
    assert_restored(dir.path(), &target, &retired);
}

#[test]
fn a_crash_before_the_new_version_is_recorded_restores_the_retired_tree() {
    let dir = tempfile::tempdir().unwrap();
    let (target, retired) = mid_swap(dir.path());
    std::fs::create_dir(&target).unwrap();
    std::fs::write(
        target.join(MANIFEST_FILENAME),
        SUBPROC_MANIFEST.replace("version: 1.0.0", "version: 1.1.0"),
    )
    .unwrap();
    assert_restored(dir.path(), &target, &retired);
}
