//! A plugin's state sidecar: `<plugin_socket_dir>/<plugin_id>-state.json`, the
//! latest event per topic the plugin host writes on each authorized publish.
//!
//! The plugin state route serves it, and the nav hub reads Navigation's pose age
//! from it. The plugin socket dir defaults to `/run/ados/plugins`, overridable via
//! `ADOS_PLUGIN_SOCKET_DIR` (the same env the plugin-host daemon reads), so both
//! daemons resolve the identical path.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use ados_protocol::sidecar::{read_fresh_at, Reading};

/// How stale a sidecar may be before a reader treats it as absent: the registry
/// window for `plugin-state`. A plugin that stops publishing (disabled / crashed
/// / no longer reporting) leaves its last sidecar on disk; beyond this window it
/// reads as absent rather than as a frozen state a client would act on.
pub const STALE_AFTER: Duration =
    Duration::from_millis(ados_protocol::paths::PLUGIN_STATE_MAX_AGE_MS);

/// The per-plugin socket directory the plugin-host daemon binds its sockets and
/// writes its state sidecars in: `plugins` under the run directory, overridable
/// via `ADOS_PLUGIN_SOCKET_DIR` (the same env the daemon reads) so both agree.
pub fn plugin_socket_dir() -> PathBuf {
    std::env::var("ADOS_PLUGIN_SOCKET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| ados_protocol::paths::run_path("plugins"))
}

/// Whether `id` can name a state sidecar: a plugin id (`com.example.follow`) or a
/// single-segment feature id (`demo`). Lowercase alphanumeric first, then lowercase
/// alphanumeric, `.` or `-`, with no `..`. The id is joined into a filesystem path,
/// and axum percent-decodes the segment, so anything that could carry a `/` or a
/// parent step must be refused before the join.
pub fn is_state_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !id.contains("..")
}

/// Whether `id` can name a plugin in a filesystem path: a state id of at most 128
/// bytes. axum percent-decodes path segments, so this runs before any join.
pub fn is_plugin_id(id: &str) -> bool {
    id.len() <= 128 && is_state_id(id)
}

/// A plugin's state sidecar document, `None` when the id cannot name one or the
/// sidecar is absent, stale (it stopped reporting), future-dated (an
/// unprovable age), torn / malformed, or not an object.
pub fn read_plugin_sidecar(
    socket_dir: &Path,
    plugin_id: &str,
    now: SystemTime,
) -> Option<Map<String, Value>> {
    if !is_state_id(plugin_id) {
        return None;
    }
    let path = socket_dir.join(format!("{plugin_id}-state.json"));
    match read_fresh_at::<Map<String, Value>>(&path, Some(STALE_AFTER), now) {
        Reading::Fresh(doc) => Some(doc),
        _ => None,
    }
}
