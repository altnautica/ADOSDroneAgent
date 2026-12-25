//! The signing key this node keeps for its own frames, beside the agent config,
//! where the router loads it ([`ados_protocol::mavlink_signing`]).
//!
//! The FC never acknowledges a key, so the working one is only ever replaced or
//! removed on proof. A new key is staged beside it before it is sent, and the
//! router moves to it once the FC signs with it: a request cut short at any
//! point leaves the node holding the key the FC uses.

use ados_control_core::state::AppState;
use ados_protocol::mavlink_signing::{Key, NodeKeys, KEY_FILE};

pub(super) fn path(state: &AppState) -> std::path::PathBuf {
    state
        .pairing_paths
        .config
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join(KEY_FILE)
}

/// Whether this node is to hold the key being enrolled: what the caller asked
/// for, else whether it holds one now, so a rotation carries it over. Never
/// with `mavlink.agent_signing` off.
pub(super) fn wanted(state: &AppState, asked: Option<bool>) -> bool {
    let config = ados_control_core::config::load_config_object(&state.pairing_paths.config);
    let enabled = config
        .pointer("/mavlink/agent_signing")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    enabled && asked.unwrap_or_else(|| NodeKeys::load(&path(state)) != NodeKeys::default())
}

/// Keep `key` beside the one in use, before it goes to the FC.
pub(super) fn stage(state: &AppState, key: &Key) -> std::io::Result<()> {
    let path = path(state);
    let mut keys = NodeKeys::load(&path);
    keys.pending = (keys.current != Some(*key)).then_some(*key);
    keys.save(&path)
}

/// The FC was seen in its new state: `key` is the only one that works, or with
/// `None` none this node may keep does.
pub(super) fn settle(state: &AppState, key: Option<&Key>) {
    let keys = NodeKeys {
        current: key.copied(),
        pending: None,
    };
    match keys.save(&path(state)) {
        Ok(()) => tracing::info!(held = key.is_some(), "signing_agent_key_settled"),
        // The staged key stays on file, and the router proves it for itself.
        Err(e) => tracing::warn!(error = %e, "signing_agent_key_settle_failed"),
    }
}
