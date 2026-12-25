//! Render-time host lookups a plugin unit depends on: the flight-controller
//! serial port to mask and the capture root to bind.

use std::collections::BTreeSet;
use std::path::Path;

use crate::sandbox::{capture_root_bind, configured_fc_serial_port, fc_port_exclusion};

/// The run-dir sidecar the plugin-host daemon records the router's live FC
/// device in (the `fc_device` state extra), so every process that renders a
/// plugin unit masks the port the router actually latched, not only a
/// configured one.
pub const FC_DEVICE_SIDECAR: &str = "plugin-fc-device";

/// The sandbox lines that depend on what this host has right now: the mask on
/// the flight controller's serial port ([`fc_serial_port_in`]) and the bind of
/// the capture root ([`capture_root_in`]). Resolved at render time from
/// `run_dir` and the agent config (`ADOS_CONFIG`).
pub(crate) fn host_path_directives(run_dir: &Path, granted: &BTreeSet<String>) -> Vec<String> {
    let port = fc_serial_port_in(run_dir, &ados_protocol::paths::config_path());
    let root = capture_root_in(
        run_dir,
        Path::new(ados_config::capture_storage::STICKY_ROOT_FILE),
    );
    let mut lines = fc_port_exclusion(granted, port.as_deref());
    lines.extend(capture_root_bind(run_dir, granted, Some(&root)));
    lines
}

/// The host capture root to bind into a capture plugin: the janitor's sidecar
/// (`capture-storage` in the path registry, under `run_dir`), else the
/// persisted `auto` choice in `sticky`, else the fallback root.
pub fn capture_root_in(run_dir: &Path, sticky: &Path) -> String {
    #[derive(serde::Deserialize)]
    struct Root {
        capture_root: String,
    }
    // Whatever its age: the root it names is where captures went, and a unit
    // rendered while the janitor is down must keep binding that one.
    ados_protocol::sidecar::read_fresh_from::<Root>(
        &ados_config::capture_storage::sidecar_path_in(run_dir),
        "capture-storage",
        std::time::SystemTime::now(),
    )
    .last_written()
    .map(|r| r.capture_root)
    .filter(|r| !r.is_empty())
    .or_else(|| ados_config::capture_storage::read_sticky(sticky).map(|s| s.root))
    .unwrap_or_else(|| ados_config::capture_storage::FALLBACK_ROOT.to_string())
}

/// The FC port: the router's live device from the sidecar under `run_dir`
/// first, else the configured `/dev/*` port in `config`, canonicalized so a
/// symlink such as `/dev/serial0` masks the node it points at.
pub fn fc_serial_port_in(run_dir: &Path, config: &Path) -> Option<String> {
    let port = read_live_fc_device(run_dir).or_else(|| {
        std::fs::read_to_string(config)
            .ok()
            .and_then(|yaml| configured_fc_serial_port(&yaml))
    })?;
    Some(canonical_device(&port))
}

/// The live FC device recorded under `run_dir`, when it names a `/dev` path.
pub fn read_live_fc_device(run_dir: &Path) -> Option<String> {
    let body = std::fs::read_to_string(run_dir.join(FC_DEVICE_SIDECAR)).ok()?;
    let device = body.trim();
    device.starts_with("/dev/").then(|| device.to_string())
}

/// Record the router's live FC device under `run_dir`. Returns whether the
/// recorded value changed (the caller re-renders the plugin units then).
pub fn record_live_fc_device(run_dir: &Path, device: &str) -> std::io::Result<bool> {
    let device = canonical_device(device);
    if read_live_fc_device(run_dir).as_deref() == Some(device.as_str()) {
        return Ok(false);
    }
    ados_protocol::sidecar::write_atomic(
        &run_dir.join(FC_DEVICE_SIDECAR),
        format!("{device}\n").as_bytes(),
        0o644,
    )?;
    Ok(true)
}

pub(super) fn canonical_device(port: &str) -> String {
    std::fs::canonicalize(port)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| port.to_string())
}
