//! Captured bytes to table effect: the receive path's whole decision, as one pure
//! function.
//!
//! Everything between "a frame came off the socket" and "the neighbour table
//! changed" lives here rather than in the platform socket code, so the entire
//! receive classification — foreign traffic, forged frames, our own loopback, a
//! real neighbour — is unit-testable on any host with no radio and no kernel filter.

use std::time::Instant;

use crate::beacon::SwarmBeacon;
use crate::crypto::{SealError, SenderNonce, SwarmCipher};
use crate::frame::{parse_frame, FrameReject, SwarmFrameKind};
use crate::neighbors::{NeighborTable, Recorded};
use ados_swarm::Merged;

/// What one captured frame did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ingest {
    /// An authenticated beacon, recorded into the table.
    Beacon(SwarmBeacon),
    /// An authenticated beacon deliberately not recorded: our own loopback, a
    /// beacon claiming the ground slot, a second sender on a peer's live slot, or
    /// a table already at its cap.
    BeaconIgnored(SwarmBeacon),
    /// A peer's fleet orders, and what this node took from them.
    Orders(Merged),
    /// Not ours, not authentic, or not fresh.
    Rejected(IngestReject),
}

/// Why a captured frame produced nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestReject {
    /// Truncated or an unwalkable radiotap header.
    Malformed,
    /// The receiver flagged the frame as failing its FCS: corrupted on the air.
    BadFcs,
    /// Another protocol on the shared adapter — in steady state, wfb-ng video that
    /// reached userspace, which means the kernel filter is not attached.
    ForeignMagic,
    /// Our magic, another fleet's id.
    ForeignFleet,
    /// The seal did not verify, was too short to carry one, or authenticated a
    /// version/kind we do not implement. Only [`SealError::BadTag`] is counted.
    Seal(SealError),
    /// Authenticated, but the body was not what its kind says.
    BadBody,
    /// Fleet orders heard while this node runs the cold-start key, under which
    /// anyone can seal a frame.
    UnboundOrders,
    /// An authentic frame its sender already delivered, or one from a sender run
    /// its slot has moved on from.
    Replayed,
}

/// Classify one captured frame and apply it to `table`, bumping at most one
/// counter.
///
/// The counter discipline matters more than it looks: `beacons_bad_magic` and
/// `beacons_bad_tag` are the two numbers a field diagnosis turns on. A nonzero
/// bad-magic count means the kernel filter is not doing its job and the whole video
/// stream is being copied to userspace; a nonzero bad-tag count means a node in
/// range holds a different fleet key. Conflating them, or counting a malformed,
/// corrupted or version-skewed frame as either, destroys both signals.
///
/// Our own transmissions come back on a monitor interface. They are recognised by
/// the cipher's per-process nonce prefix, not by slot, so a peer provisioned with
/// this node's slot is still heard (and flagged as a conflict by the table).
pub fn ingest_frame(
    buf: &[u8],
    fleet_id: u16,
    cipher: &SwarmCipher,
    table: &mut NeighborTable,
    now: Instant,
) -> Ingest {
    let captured = match parse_frame(buf, fleet_id) {
        Ok(c) => c,
        Err(FrameReject::Malformed) => return Ingest::Rejected(IngestReject::Malformed),
        // Corruption on the air is neither a filter fault nor a key mismatch.
        Err(FrameReject::BadFcs) => return Ingest::Rejected(IngestReject::BadFcs),
        Err(FrameReject::ForeignMagic) => {
            table.record_bad_magic();
            return Ingest::Rejected(IngestReject::ForeignMagic);
        }
        // Another fleet's frame is not a fault of ours and not a forgery: two
        // fleets sharing a channel is a supported configuration, so it is counted
        // as neither bad magic nor bad tag.
        Err(FrameReject::ForeignFleet) => return Ingest::Rejected(IngestReject::ForeignFleet),
    };

    let (kind, body) = match cipher.open(captured.payload) {
        Ok(v) => v,
        Err(e) => {
            // Only a failed tag says "a different fleet key". A payload too short
            // to carry a seal is malformed; an authenticated frame with a version
            // or kind this build does not implement is a version skew inside the
            // fleet, like a wrong-length beacon body. Neither is counted.
            if e == SealError::BadTag {
                table.record_bad_tag();
            }
            return Ingest::Rejected(IngestReject::Seal(e));
        }
    };
    // `open` accepted the payload, so it carries at least a nonce and the tag
    // verified under exactly this one.
    let sender = SenderNonce::from_wire(captured.payload)
        .expect("an opened payload is longer than its nonce");

    match kind {
        SwarmFrameKind::Beacon => match SwarmBeacon::decode(&body) {
            Some(beacon) if cipher.is_own(&sender) => Ingest::BeaconIgnored(beacon),
            Some(beacon) => match table.record(beacon, sender, captured.rssi_dbm, now) {
                Recorded::Accepted | Recorded::OwnSlotConflict => Ingest::Beacon(beacon),
                Recorded::Ignored | Recorded::SecondSender => Ingest::BeaconIgnored(beacon),
                Recorded::Replayed => Ingest::Rejected(IngestReject::Replayed),
            },
            // Authenticated by a fleet member but the wrong length: a version skew
            // inside one fleet, not an attack, so it is not a bad tag.
            None => Ingest::Rejected(IngestReject::BadBody),
        },
        // A replayed frame changes nothing: its epochs are already held.
        SwarmFrameKind::Orders => match crate::orders::decode(&body) {
            None => Ingest::Rejected(IngestReject::BadBody),
            Some(_) if !table.fleet_key_bound() => Ingest::Rejected(IngestReject::UnboundOrders),
            Some(_) if cipher.is_own(&sender) => Ingest::Orders(Merged::default()),
            Some(orders) => Ingest::Orders(table.merge_orders(&orders, now)),
        },
    }
}

#[cfg(test)]
mod tests;
