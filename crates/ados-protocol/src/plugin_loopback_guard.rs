//! The plugin loopback-guard verdict sidecar.
//!
//! The plugin-host daemon loads an nftables rule at startup that keeps a plugin
//! granted `network.outbound` off the agent's own loopback listeners, and
//! records whether it loaded here. The plugin lifecycle reads it before it
//! grants network access or renders a unit with it; the status surface reports
//! it. An absent or unreadable sidecar is `unavailable`: until the daemon has
//! loaded the rule, nothing may assume it is there.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The guard verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardState {
    /// `true` when the rule is loaded.
    pub active: bool,
    /// Why the guard is not active; empty when it is.
    #[serde(default)]
    pub reason: String,
}

impl GuardState {
    /// An inactive verdict carrying `reason`.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            active: false,
            reason: reason.into(),
        }
    }

    /// The status-surface word for this verdict.
    pub fn label(&self) -> &'static str {
        if self.active {
            "active"
        } else {
            "unavailable"
        }
    }
}

/// Read the verdict at `path`; absent or unparseable reads `unavailable`.
pub fn read_state_at(path: &Path) -> GuardState {
    crate::sidecar::read_fresh_from(path, "plugin-loopback-guard", std::time::SystemTime::now())
        .fresh()
        .unwrap_or_else(|| GuardState::unavailable("the plugin host has not loaded the guard"))
}

/// [`read_state_at`] against the canonical sidecar.
pub fn read_state() -> GuardState {
    read_state_at(&crate::paths::plugin_loopback_guard_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_or_garbled_sidecar_reads_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::paths::PLUGIN_LOOPBACK_GUARD_JSON);
        assert_eq!(read_state_at(&path).label(), "unavailable");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_state_at(&path).label(), "unavailable");
        std::fs::write(&path, r#"{"active":true}"#).unwrap();
        assert_eq!(read_state_at(&path).label(), "active");
    }
}
