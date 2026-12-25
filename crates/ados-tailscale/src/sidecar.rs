//! The `tailscale-status` sidecar (`/run/ados/tailscale.json`): the last
//! [`TailscaleStatus`] read on this node, rewritten by the supervisor every ten
//! seconds and by the control API right after every action.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::TailscaleStatus;

/// The sidecar's default path, under the run directory.
pub fn default_path() -> PathBuf {
    ados_protocol::paths::tailscale_status_json()
}

/// Write `status` to the sidecar at `path` atomically (world-readable: it
/// carries no secret).
pub fn write(path: &Path, status: &TailscaleStatus) -> std::io::Result<()> {
    ados_protocol::sidecar::write_json_atomic(path, status, 0o644)
}

/// The status in the sidecar at `path`, with its age. `None` when the file is
/// absent, unreadable, malformed or of another schema version.
pub fn read(path: &Path) -> Option<(TailscaleStatus, Duration)> {
    let now = SystemTime::now();
    // The caller judges the age it is handed, against its own refresh period.
    let status: TailscaleStatus =
        ados_protocol::sidecar::read_fresh_from(path, "tailscale-status", now).last_written()?;
    if status.schema != crate::STATUS_SCHEMA {
        return None;
    }
    let age = ados_protocol::sidecar::file_age(path, now).unwrap_or(Duration::MAX);
    Some((status, age))
}

/// Read the current status and write it to the sidecar at `path`, logging a
/// write failure. Returns the status read.
pub async fn refresh(path: &Path) -> TailscaleStatus {
    let status = crate::status().await;
    if let Err(e) = write(path, &status) {
        tracing::warn!(error = %e, path = %path.display(), "tailscale_sidecar_write_failed");
    }
    status
}
