//! FHSS hop supervisor — HopAnnounce/HopAck/PresenceBeacon protocol.
//!
//! The drone-side supervisor:
//! - Broadcasts HopAnnounce on 127.0.0.1:5803 every 100ms for up to 3s.
//! - Waits for a HopAck (echo on UDP 5810) before executing the hop.
//! - Executes: stop wfb_tx → iw set channel → start wfb_tx.
//! - Returns to home channel 149 when peer is stale (>25s since last beacon).
//! - Does not hop until first peer ACK is received (_was_linked gate).
//!
//! ## The flip time is relative
//!
//! A HopAnnounce carries the milliseconds remaining until the flip, measured
//! when that announce was sent, not a wall-clock instant. Each side schedules
//! the flip against its own monotonic clock from the moment it sent or received
//! the frame, so a ground station and a drone with unsynchronised clocks (no
//! NTP in the field, no RTC on the boards) still flip within one link latency
//! of each other.

use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::keys::SharedKey;

/// Control-plane broadcast port (wfb_tx listens on this loopback UDP port).
pub const HOP_CONTROL_PORT: u16 = 5803;
/// HopAck return port.
pub const HOP_ACK_PORT: u16 = 5810;
/// PresenceBeacon interval.
pub const PRESENCE_INTERVAL: Duration = Duration::from_secs(10);
/// Time without a peer beacon before returning to home channel.
pub const PEER_STALE_SECS: f64 = 25.0;
/// How long a ground station's word that hopping is off holds after the last
/// beacon that said so: a dozen beacons, since it matters most on a channel that
/// loses them. A station that hops again says that in its next one.
pub const HOPPING_OFF_FOR: Duration = Duration::from_secs(120);
/// Broadcast rounds per hop announcement.
const HOP_BROADCAST_ROUNDS: u32 = 30;
/// Interval between rounds.
const HOP_BROADCAST_INTERVAL: Duration = Duration::from_millis(100);
/// How long after the first announce the coordinated flip fires.
pub const HOP_COUNTDOWN: Duration = Duration::from_millis(3000);

const HOP_MAGIC: &[u8; 8] = b"AD05HOP1";
const PRESENCE_MAGIC: &[u8; 8] = b"AD05PRES";
/// Version 3: bytes `[9..17]` are a relative `delay_ms`. Version 2 carried a
/// wall-clock epoch and is refused.
const HOP_VERSION: u8 = 3;
const PRESENCE_VERSION: u8 = 1;

/// Trigger byte values.
///
/// `Manual` is an operator-initiated coordinated hop (the radio command socket):
/// it announces + dwell-syncs exactly like a periodic/reactive hop so the ground
/// station follows, and is recorded in the hop history under the "manual" label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HopTrigger {
    Periodic = 0,
    Reactive = 1,
    Manual = 2,
}

impl HopTrigger {
    /// The trigger's name in the hop history of both ends.
    pub fn label(self) -> &'static str {
        match self {
            HopTrigger::Periodic => "periodic",
            HopTrigger::Reactive => "reactive",
            HopTrigger::Manual => "manual",
        }
    }
}

/// Build the 32-byte pair key by SHA-256 of the HMAC derivation string + the
/// 64-byte `/etc/drone.key` shared secret.  Before bind the cold-start
/// constant is used instead.
pub fn derive_pair_key(drone_key: Option<&[u8]>) -> [u8; 32] {
    let mut h = Sha256::new();
    match drone_key {
        Some(key) => {
            h.update(b"ados/wfb/hop/v2\n");
            h.update(key);
        }
        None => {
            // Cold-start fallback — identical on both sides before bind.
            h.update(b"ados/wfb/hop/v2/cold-start");
        }
    }
    h.finalize_reset().into()
}

/// The hop/presence pair key for what the shared-key read found: the bound key,
/// the cold-start constant on a node that has never been bound, or `None` when a
/// key file exists but cannot be read. `None` means the control plane must not
/// authenticate anything: falling back to the public constant there would let
/// anyone in range forge hop and presence frames to a bound node.
pub fn pair_key_for(shared: &SharedKey) -> Option<[u8; 32]> {
    match shared {
        SharedKey::Bound(key) => Some(derive_pair_key(Some(key))),
        SharedKey::Absent => Some(derive_pair_key(None)),
        SharedKey::Unavailable(_) => None,
    }
}

/// The status label for what the shared-key read found, as the hop sidecars
/// publish it: `bound`, `cold_start` or `key_unavailable`.
pub fn key_status(shared: &SharedKey) -> &'static str {
    match shared {
        SharedKey::Bound(_) => "bound",
        SharedKey::Absent => "cold_start",
        SharedKey::Unavailable(_) => "key_unavailable",
    }
}

// Convenience alias.
type HmacSha256 = Hmac<Sha256>;

/// Sign a byte slice with the pair key.
fn sign(data: &[u8], pair_key: &[u8; 32]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(pair_key).expect("HMAC key length valid");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// Build a 51-byte HopAnnounce packet.
///
/// Layout:
///   [0..8]  magic "AD05HOP1"
///   [8]     version = 3
///   [9..17] delay_ms as big-endian u64: milliseconds from this frame until
///           the flip
///   [17]    target_channel
///   [18]    trigger byte
///   [19..51] HMAC-SHA256 of bytes [0..19]
pub fn build_hop_announce(
    delay_ms: u64,
    target_channel: u8,
    trigger: HopTrigger,
    pair_key: &[u8; 32],
) -> [u8; 51] {
    let mut pkt = [0u8; 51];
    pkt[0..8].copy_from_slice(HOP_MAGIC);
    pkt[8] = HOP_VERSION;
    pkt[9..17].copy_from_slice(&delay_ms.to_be_bytes());
    pkt[17] = target_channel;
    pkt[18] = trigger as u8;
    let sig = sign(&pkt[0..19], pair_key);
    pkt[19..51].copy_from_slice(&sig);
    pkt
}

/// Verify a received HopAnnounce or HopAck packet: length, magic, version and
/// HMAC.
pub fn verify_hop_packet(pkt: &[u8], pair_key: &[u8; 32]) -> bool {
    if pkt.len() != 51 {
        return false;
    }
    if &pkt[0..8] != HOP_MAGIC || pkt[8] != HOP_VERSION {
        return false;
    }
    let expected = sign(&pkt[0..19], pair_key);
    expected == pkt[19..51]
}

/// The `delay_ms` a verified HopAnnounce carries at bytes `[9..17]`. `None` if
/// the slice is too short to hold the field.
pub fn hop_announce_delay_ms(pkt: &[u8]) -> Option<u64> {
    pkt.get(9..17)
        .map(|b| u64::from_be_bytes(b.try_into().expect("9..17 is exactly 8 bytes")))
}

/// Build a 68-byte PresenceBeacon.
///
/// Layout:
///   [0..8]  magic "AD05PRES"
///   [8]     version = 1
///   [9..25] device_id (16B ASCII, zero-padded)
///   [25]    role: 0x01=drone, 0x02=gs
///   [26]    current channel
///   [27]    from a drone: rssi_dbm (i8); from a ground station: flags, bit 0
///           set while hopping is off ([`build_ground_beacon`])
///   [28..36] epoch_ms as big-endian u64
///   [36..68] HMAC-SHA256 of bytes [0..36]
pub fn build_presence_beacon(
    device_id: &str,
    role_drone: bool,
    channel: u8,
    rssi_dbm: i8,
    epoch_ms: u64,
    pair_key: &[u8; 32],
) -> [u8; 68] {
    let mut pkt = [0u8; 68];
    pkt[0..8].copy_from_slice(PRESENCE_MAGIC);
    pkt[8] = PRESENCE_VERSION;
    // Device id: up to 16 ASCII bytes, zero-padded.
    let id_bytes = device_id.as_bytes();
    let id_len = id_bytes.len().min(16);
    pkt[9..9 + id_len].copy_from_slice(&id_bytes[..id_len]);
    pkt[25] = if role_drone { 0x01 } else { 0x02 };
    pkt[26] = channel;
    pkt[27] = rssi_dbm as u8;
    pkt[28..36].copy_from_slice(&epoch_ms.to_be_bytes());
    let sig = sign(&pkt[0..36], pair_key);
    pkt[36..68].copy_from_slice(&sig);
    pkt
}

/// Ground flag: this station keeps to fixed channels and follows no hop.
const GROUND_HOPPING_OFF: u8 = 1;

/// Build a ground station's PresenceBeacon. `hopping_off` tells the drones that
/// no hop will be followed, so they neither scan nor announce. The byte that
/// carries it is a signal level a ground station never had to report, and always
/// 0 from a station that does not know the flag.
pub fn build_ground_beacon(
    device_id: &str,
    channel: u8,
    hopping_off: bool,
    epoch_ms: u64,
    pair_key: &[u8; 32],
) -> [u8; 68] {
    let flags = if hopping_off { GROUND_HOPPING_OFF } else { 0 };
    build_presence_beacon(device_id, false, channel, flags as i8, epoch_ms, pair_key)
}

/// Wall-clock unix seconds, for the sidecar timestamps the cross-process
/// heartbeat reader compares against `time.time()`. Gating uses monotonic
/// `Instant` separately so a wall-clock step never breaks staleness logic.
pub fn now_unix() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Decoded peer info from a PresenceBeacon (after HMAC verification).
#[derive(Debug, Clone)]
pub struct PeerPresence {
    pub device_id: String,
    pub role: String, // "drone" | "gs" | "unknown"
    pub channel: u8,
    /// 0 from a ground station, which reports none.
    pub rssi_dbm: i8,
    /// A ground station that keeps to fixed channels and follows no hop.
    pub hopping_off: bool,
}

/// Verify + parse a 68-byte PresenceBeacon. `None` on bad length/magic/HMAC.
/// Layout matches [`build_presence_beacon`].
pub fn parse_presence_beacon(pkt: &[u8], pair_key: &[u8; 32]) -> Option<PeerPresence> {
    if pkt.len() != 68 || &pkt[0..8] != PRESENCE_MAGIC {
        return None;
    }
    if sign(&pkt[0..36], pair_key) != pkt[36..68] {
        return None;
    }
    let end = pkt[9..25].iter().position(|&b| b == 0).unwrap_or(16);
    let device_id = String::from_utf8_lossy(&pkt[9..9 + end]).into_owned();
    let role = match pkt[25] {
        0x01 => "drone",
        0x02 => "gs",
        _ => "unknown",
    }
    .to_string();
    let ground = role == "gs";
    Some(PeerPresence {
        device_id,
        role,
        channel: pkt[26],
        rssi_dbm: if ground { 0 } else { pkt[27] as i8 },
        hopping_off: ground && pkt[27] & GROUND_HOPPING_OFF != 0,
    })
}

/// Verify a 51-byte HopAck and return its target channel (byte 17), so the
/// drone can match the ACK to the hop it announced. `None` if invalid.
pub fn parse_hop_ack(pkt: &[u8], pair_key: &[u8; 32]) -> Option<u8> {
    if verify_hop_packet(pkt, pair_key) {
        Some(pkt[17])
    } else {
        None
    }
}

/// Verify a 51-byte HopAnnounce and return its target channel (byte 17) +
/// trigger label, so the receiver can ACK the announce and record the follow
/// with the real trigger instead of a hardcoded label. `None` on bad
/// length/magic/HMAC. The wire layout matches [`build_hop_announce`]; an
/// unknown trigger byte is reported as "periodic" (the conservative default).
pub fn parse_hop_announce(pkt: &[u8], pair_key: &[u8; 32]) -> Option<(u8, &'static str)> {
    if !verify_hop_packet(pkt, pair_key) {
        return None;
    }
    let channel = pkt[17];
    let trigger = match pkt[18] {
        x if x == HopTrigger::Reactive as u8 => HopTrigger::Reactive,
        x if x == HopTrigger::Manual as u8 => HopTrigger::Manual,
        _ => HopTrigger::Periodic,
    };
    Some((channel, trigger.label()))
}

pub mod caps;
pub mod keyed;
mod state;
pub mod width_switch;
pub use state::{respawn_channel, HopHistoryEntry, HopState};

/// Wall-clock unix milliseconds, the diagnostic stamp a PresenceBeacon carries.
pub fn now_unix_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The `delay_ms` to put in an announce sent at `now` for a flip at `deadline`.
pub fn delay_until_ms(deadline: Instant, now: Instant) -> u64 {
    deadline.saturating_duration_since(now).as_millis() as u64
}

/// Broadcast rounds per HopAnnounce: up to 30, 100ms apart. The caller handles
/// the actual UDP sends.
pub fn hop_announce_rounds() -> u32 {
    HOP_BROADCAST_ROUNDS
}
pub fn hop_announce_interval() -> Duration {
    HOP_BROADCAST_INTERVAL
}

#[cfg(test)]
mod tests;
