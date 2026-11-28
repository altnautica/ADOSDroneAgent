//! Linked WFB peers: the relay peer list + freshest-peer scalars.

use ados_control_gs::linked_peers::{
    fresh_linked_peer_rows_in, now_unix_secs, LinkedPeerRow, LINKED_PEERS_SIDECAR,
};
use ados_protocol::paths::run_dir;
use serde_json::json;
use serde_json::Value;
use std::path::Path;

/// The linked-WFB-peers fold for the consolidated body: the fresh peer set as the
/// top-level `linked_peers` array plus the freshest peer's `peerDeviceId` /
/// `peerRssiDbm` scalars, so a GCS paired LOCAL-FIRST to a ground node can
/// transitively enrol each drone that node relays over WFB — the exact signal the
/// cloud heartbeat carries, now on the PRIMARY LAN path.
///
/// Each array entry is served in the SNAKE_CASE shape the GCS
/// `FullStatusResponse.linked_peers` reader consumes: `device_id` / `role` /
/// `channel` / `rssi_dbm` / `seen_at_unix`. The sidecar writes the last-decode
/// time as `last_seen_unix`; the reader keys on `seen_at_unix`, so it is REMAPPED
/// on emit. The scalars `peerDeviceId` / `peerRssiDbm` are camelCase, the
/// single-peer fallback the GCS reads until it prefers the list.
///
/// PROFILE-AGNOSTIC by construction — it reads the sidecar, not the profile — and
/// staleness-gated per entry, so the fold is absent (no keys) on a drone / a
/// peerless ground node / a node whose relay lane went quiet, never a fabricated
/// block.
pub(crate) fn read_linked_peers() -> Vec<(String, Value)> {
    read_linked_peers_in(&run_dir().join(LINKED_PEERS_SIDECAR), now_unix_secs())
}

/// The path + now injectable core of [`read_linked_peers`], so a test drives the
/// freshness gate deterministically against a tempdir. The rows come through
/// the fleet reconcilers' own freshness window
/// ([`fresh_linked_peer_rows_in`]); the whole fold is omitted when no fresh,
/// id-bearing peer survives.
pub(crate) fn read_linked_peers_in(path: &Path, now: f64) -> Vec<(String, Value)> {
    let fresh = fresh_linked_peer_rows_in(path, now);
    if fresh.is_empty() {
        return Vec::new();
    }

    // The freshest peer (max last-seen) backs the single-peer scalar fallback.
    // A drone waiting on the provisional lane is not the peer this ground
    // links with, so it backs the scalars only when nothing else is heard.
    let by_last_seen = |a: &&LinkedPeerRow, b: &&LinkedPeerRow| {
        a.last_seen_unix
            .partial_cmp(&b.last_seen_unix)
            .unwrap_or(std::cmp::Ordering::Equal)
    };
    let freshest = fresh
        .iter()
        .filter(|p| !p.provisional)
        .max_by(by_last_seen)
        .or_else(|| fresh.iter().max_by(by_last_seen))
        .expect("fresh is non-empty");

    let entries: Vec<Value> = fresh
        .iter()
        .map(|p| {
            json!({
                "device_id": p.device_id,
                "role": p.role,
                "channel": p.channel,
                "rssi_dbm": p.rssi_dbm,
                // The sidecar writes `last_seen_unix`; the GCS reader keys on
                // `seen_at_unix`. Remap on emit so this LAN producer stays in
                // lockstep with the FullStatusResponse.linked_peers reader.
                "seen_at_unix": p.last_seen_unix,
                // Which fleet slot's receiver decoded the beacon, so a peer
                // heard on a slot other than its own is visible.
                "slot": p.slot,
            })
        })
        .collect();

    vec![
        ("linked_peers".to_string(), Value::Array(entries)),
        ("peerDeviceId".to_string(), json!(freshest.device_id)),
        ("peerRssiDbm".to_string(), json!(freshest.rssi_dbm)),
    ]
}
