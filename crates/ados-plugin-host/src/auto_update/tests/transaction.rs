//! What an update does to the running version when a download fails, the
//! vehicle arms, the new version does not start, or the power goes.

use super::*;
use crate::download::{DownloadBody, DownloadError, DownloadSource, StaticDownloadSource};
use crate::state::{load_state, save_state, UpdateInProgress};
use crate::systemd::unit_name_for;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

const ID: &str = "com.example.thermal";
const PAYLOAD: &[u8] = b"payload";

/// `manifest` with one payload, at a URL of its own per version.
fn payload_manifest(version: &str) -> String {
    use sha2::Digest;
    format!(
        "{}  payloads:\n    - path: models/net.bin\n      source: {}\n      sha256: {}\n      size_bytes: {}\n",
        manifest(version, &["hardware.spi"]),
        payload_url(version),
        hex::encode(sha2::Sha256::digest(PAYLOAD)),
        PAYLOAD.len()
    )
}

fn payload_url(version: &str) -> String {
    format!("https://github.com/example/releases/download/v{version}/net.bin")
}

/// A registry source offering 1.1.0 with its payload.
fn payload_update() -> FakeSource {
    let mut src = source("1.1.0", &["hardware.spi"]);
    src.archive = archive(&payload_manifest("1.1.0"));
    src
}

/// A running 1.0.0 with a payload, whose controller downloads from `payloads`.
fn running_with(
    dir: &Path,
    backend: &Arc<FlakyBackend>,
    payloads: impl DownloadSource + 'static,
) -> Mutex<PluginSupervisor> {
    let mut sup = PluginSupervisor::new(paths_in(dir), false, None, "1.0.0")
        .with_backend(backend.clone())
        .with_download_source(Arc::new(payloads));
    let v1 = parse_archive_bytes(archive(&payload_manifest("1.0.0"))).unwrap();
    sup.install_contents(v1, Path::new("/tmp/v1.adosplug"))
        .unwrap();
    sup.grant_permission(ID, "hardware.spi").unwrap();
    sup.enable(ID).unwrap();
    backend.inner.clear_calls();
    Mutex::new(sup)
}

/// The controller a restarted host builds over the same files.
fn restarted(dir: &Path, backend: &Arc<FlakyBackend>) -> PluginSupervisor {
    let mut sup =
        PluginSupervisor::new(paths_in(dir), false, None, "1.0.0").with_backend(backend.clone());
    sup.discover().unwrap();
    sup
}

fn assert_untouched(sup: &Mutex<PluginSupervisor>, backend: &FlakyBackend) {
    let rec = installed(sup);
    assert_eq!(rec.version, "1.0.0");
    assert_eq!(rec.status, PluginStatus::Running);
    assert_eq!(rec.update_in_progress, None);
    assert!(
        !backend.inner.called("stop_disable", &unit_name_for(ID)),
        "the running version was stopped: {:?}",
        backend.inner.calls()
    );
}

#[test]
fn a_failed_payload_download_leaves_the_old_version_running() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(FlakyBackend::default());
    // Only the installed version's payload can be downloaded.
    let payloads = StaticDownloadSource::default().with(&payload_url("1.0.0"), PAYLOAD.to_vec());
    let sup = running_with(dir.path(), &backend, payloads);

    assert_eq!(outcome(&sup, &payload_update()), Outcome::Failed);
    assert_untouched(&sup, &backend);
    let error = last_attempt(&sup)["error"].as_str().unwrap().to_string();
    assert!(error.contains("models/net.bin"), "{error}");
    // Nothing is left beside the install.
    let left: Vec<String> = std::fs::read_dir(dir.path().join("plugins"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, [ID]);
}

/// Serves every payload; the vehicle arms while 1.1.0's is downloading.
struct ArmsDuringDownload(Arc<AtomicBool>);

impl DownloadSource for ArmsDuringDownload {
    fn open(&self, url: &str) -> Result<DownloadBody, DownloadError> {
        if url == payload_url("1.1.0") {
            self.0.store(true, SeqCst);
        }
        StaticDownloadSource::default()
            .with(url, PAYLOAD.to_vec())
            .open(url)
    }
}

#[test]
fn arming_during_a_payload_download_stops_the_update() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(FlakyBackend::default());
    let armed = Arc::new(AtomicBool::new(false));
    let sup = running_with(dir.path(), &backend, ArmsDuringDownload(armed.clone()));
    let probe = Toggle(armed);

    // Deferred, so the loop rechecks soon rather than a day later.
    assert!(run_cycle(&sup, &payload_update(), None, &probe).is_none());
    assert!(probe.treated_as_armed(), "the payload was being downloaded");
    assert_untouched(&sup, &backend);
    assert!(!dir.path().join(format!("plugins/.{ID}.staging")).exists());

    // A disarmed vehicle takes the update.
    assert_eq!(outcome(&sup, &payload_update()), Outcome::SilentInstall);
    let rec = installed(&sup);
    assert_eq!(rec.version, "1.1.0");
    assert_eq!(rec.status, PluginStatus::Running);
    assert_eq!(rec.update_in_progress, None);
}

#[test]
fn a_version_that_does_not_start_is_started_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(FlakyBackend::default());
    let sup = running_with(dir.path(), &backend, ArmsDuringDownload(Arc::default()));

    backend.failing.store(true, SeqCst);
    assert_eq!(outcome(&sup, &payload_update()), Outcome::Failed);
    let rec = installed(&sup);
    assert_eq!(rec.version, "1.1.0");
    assert_ne!(rec.status, PluginStatus::Running);
    assert!(rec.update_in_progress.is_some());

    // The record outlives the process, and a start that fails again keeps it.
    let mut sup = restarted(dir.path(), &backend);
    resume_updates(&mut sup, false);
    assert!(sup.find_install(ID).unwrap().update_in_progress.is_some());

    backend.failing.store(false, SeqCst);
    resume_updates(&mut sup, false);
    let rec = sup.find_install(ID).unwrap();
    assert_eq!(rec.status, PluginStatus::Running);
    assert_eq!(rec.update_in_progress, None);
    assert!(state::granted_caps(rec).contains("hardware.spi"));
}

/// Rewrite the saved record as a power loss would have left it.
fn power_lost(dir: &Path, edit: impl FnOnce(&mut PluginInstall)) {
    let path = paths_in(dir).state_path;
    let mut installs = load_state(Some(&path));
    edit(&mut installs[0]);
    installs[0].update_in_progress = Some(UpdateInProgress {
        grants: ["hardware.spi".to_string()].into(),
    });
    save_state(&installs, Some(&path)).unwrap();
}

#[test]
fn an_update_cut_short_by_a_power_loss_completes_with_its_grants() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(FlakyBackend::default());
    drop(running_with(
        dir.path(),
        &backend,
        ArmsDuringDownload(Arc::default()),
    ));

    // After the new record was saved: installed, with no grants yet.
    power_lost(dir.path(), |rec| {
        rec.status = PluginStatus::Installed;
        rec.permissions.clear();
    });
    let mut sup = restarted(dir.path(), &backend);
    resume_updates(&mut sup, false);
    let rec = sup.find_install(ID).unwrap();
    assert_eq!(rec.status, PluginStatus::Running);
    assert_eq!(rec.update_in_progress, None);
    assert!(state::granted_caps(rec).contains("hardware.spi"));

    // Before the swap: the record says running, but the unit was stopped.
    power_lost(dir.path(), |_| {});
    backend.stopped.store(true, SeqCst);
    let mut sup = restarted(dir.path(), &backend);
    // An armed vehicle's running plugins are left alone.
    resume_updates(&mut sup, true);
    assert!(backend.stopped.load(SeqCst));
    resume_updates(&mut sup, false);
    assert!(!backend.stopped.load(SeqCst), "the unit was started");
    let rec = sup.find_install(ID).unwrap();
    assert_eq!(rec.status, PluginStatus::Running);
    assert_eq!(rec.update_in_progress, None);
}

#[test]
fn an_operator_disable_cancels_an_unfinished_update() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(FlakyBackend::default());
    let sup = running_with(dir.path(), &backend, ArmsDuringDownload(Arc::default()));
    backend.failing.store(true, SeqCst);
    assert_eq!(outcome(&sup, &payload_update()), Outcome::Failed);
    backend.failing.store(false, SeqCst);

    let mut sup = sup.into_inner().unwrap();
    sup.disable(ID).unwrap();
    resume_updates(&mut sup, false);
    let rec = sup.find_install(ID).unwrap();
    assert_eq!(rec.status, PluginStatus::Disabled);
    assert_eq!(rec.update_in_progress, None);
}
