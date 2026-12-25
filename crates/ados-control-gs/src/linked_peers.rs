//! The linked-WFB-peers sidecar: the drones the receive-side presence listener
//! currently decodes. One freshness window serves the status fold and the fleet
//! reconcilers, so they agree on which peers are heard.

use std::path::Path;

/// The linked-WFB-peers snapshot sidecar filename under the run dir. The
/// receive-side presence listener rewrites it ~every 5 s with every drone whose
/// PresenceBeacon it currently decodes (the sibling the cloud heartbeat folds).
pub const LINKED_PEERS_SIDECAR: &str = ados_protocol::paths::LINKED_PEERS_JSON;

/// A linked peer whose last decoded beacon is older than this reads as stale and
/// is dropped: the receive listener's own prune window, which is the radio's
/// peer-stale threshold. Per-entry gating also covers the dead-writer case: a
/// stale file's entries are all old, so the whole fold reads absent rather than
/// republishing ghost peers.
pub const LINKED_PEER_STALE_S: f64 = ados_groundlink::presence::LINKED_PEER_STALE_AFTER_S;

/// One raw peer row as the linked-peers sidecar writes it (snake_case, the
/// receive listener's `LinkedPeer`). The sidecar's `version` / `wall_time_unix`
/// header keys are ignored as unknown fields, exactly like the cloud fold.
#[derive(Debug, Default, Clone, serde::Deserialize)]
pub struct LinkedPeerRow {
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub channel: u8,
    #[serde(default)]
    pub rssi_dbm: i8,
    #[serde(default)]
    pub last_seen_unix: f64,
    /// The fleet slot whose receive chain decoded the beacon.
    #[serde(default)]
    pub slot: Option<u8>,
    /// Heard on the provisional lane: a drone this ground paired but has not
    /// yet addressed, still on the default fleet while this ground is on
    /// another (absent, so false, for every other peer).
    #[serde(default)]
    pub provisional: bool,
}

/// The linked-peers sidecar document (the peer list plus header keys we ignore).
#[derive(Debug, Default, serde::Deserialize)]
struct LinkedPeersDoc {
    #[serde(default)]
    peers: Vec<LinkedPeerRow>,
}

/// Every fresh, id-bearing peer row the sidecar at `path` currently holds.
/// Absent / unreadable / unparseable reads as no peers; each entry is gated on
/// the prune window (a future timestamp counts as fresh, tolerating clock
/// skew, matching the cloud fold).
///
/// The status fold and the fleet-enrolment reconciler both gate on this one
/// window. Two independently-maintained staleness gates over one sidecar drift
/// apart, and the direction that matters is the silent one: a slot issued to a
/// peer the status fold already considers gone.
pub fn fresh_linked_peer_rows_in(path: &Path, now: f64) -> Vec<LinkedPeerRow> {
    let Some(doc) = ados_protocol::sidecar::read_fresh_from::<LinkedPeersDoc>(
        path,
        "linked-peers",
        std::time::SystemTime::now(),
    )
    .fresh() else {
        return Vec::new();
    };
    doc.peers
        .into_iter()
        .filter(|p| !p.device_id.is_empty())
        .filter(|p| p.last_seen_unix > 0.0 && (now - p.last_seen_unix) <= LINKED_PEER_STALE_S)
        .collect()
}

/// The current wall-clock time in seconds (float) since the Unix epoch, the
/// clock the sidecar's `last_seen_unix` stamps are on.
pub fn now_unix_secs() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
