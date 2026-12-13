//! RadioCaps: the userspace radio's capability advertisement on the control
//! plane, and the link PHY both ends agree on from it.
//!
//! A node on the userspace backend sends a 46-byte RadioCaps every second on
//! control port 1, next to HopAnnounce (51 bytes) and PresenceBeacon (68
//! bytes). Every control-plane receiver gates on exact length before parsing,
//! so a kernel-path node drops it unread and never sends one. A feature is
//! used toward a peer only while both ends advertise it: the local end by
//! sending, the peer by a RadioCaps heard within [`CAPS_FRESH`]. Otherwise the
//! link runs the 20 MHz, no-LDPC baseline.
//!
//! The `tsf_us` field is the sender's slot clock ([`slot_clock_us`]): a
//! monotonic microsecond count the receiver aligns slot boundaries to.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::sign;

/// Frame length.
pub const RADIO_CAPS_LEN: usize = 46;
/// Wire version, the `radio.caps` contract version.
pub const RADIO_CAPS_VERSION: u8 = 1;
const RADIO_CAPS_MAGIC: &[u8; 4] = b"ADRC";
/// Bytes covered by the HMAC.
const SIGNED_LEN: usize = 30;

/// Send interval while nothing is pending.
pub const CAPS_INTERVAL: Duration = Duration::from_secs(1);
/// Send interval while a width switch is pending or being acknowledged.
pub const CAPS_SWITCH_INTERVAL: Duration = Duration::from_millis(100);
/// A peer's advertisement counts for this long after it was heard.
pub const CAPS_FRESH: Duration = Duration::from_secs(5);

/// `flags` bit 0: a width switch to the single width in `widths` is pending.
pub const FLAG_SWITCH_PENDING: u8 = 1 << 0;
/// `flags` bit 1: this node runs keyed hopping (`video.wfb.hop_mode: keyed`).
/// Both ends must set it before either leaves the coordinated hop.
pub const FLAG_KEYED_HOP: u8 = 1 << 1;

/// The baseline width every node supports.
pub const BASELINE_WIDTH_MHZ: u8 = 20;
/// Widths in `widths` bit order: bit 0..4 = 5/10/20/40/80 MHz.
const WIDTHS_MHZ: [u8; 5] = [5, 10, 20, 40, 80];

/// Whether `width_mhz` is narrowband (5 or 10 MHz): set by the firmware image
/// loaded at adapter open, so never switched live.
pub fn is_narrowband(width_mhz: u8) -> bool {
    width_mhz <= 10
}

/// The `widths` bit of a channel width, `None` for an unknown width.
pub fn width_bit(mhz: u8) -> Option<u8> {
    WIDTHS_MHZ.iter().position(|&w| w == mhz).map(|i| 1 << i)
}

/// The width a single-bit `widths` value names.
pub fn width_of_bit(bits: u8) -> Option<u8> {
    (bits.count_ones() == 1)
        .then(|| WIDTHS_MHZ.get(bits.trailing_zeros() as usize).copied())
        .flatten()
}

/// The first 8 bytes of SHA-256 over a device id: the sender identity a
/// RadioCaps carries (a receiver drops its own frames by it).
pub fn device_id_hash(device_id: &str) -> [u8; 8] {
    let d = Sha256::digest(device_id.as_bytes());
    d[..8].try_into().expect("8 of 32 bytes")
}

/// Microseconds on this process's monotonic slot clock.
pub fn slot_clock_us() -> u64 {
    slot_clock_us_at(Instant::now())
}

/// The slot clock at `at`.
pub fn slot_clock_us_at(at: Instant) -> u64 {
    static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    at.saturating_duration_since(*EPOCH).as_micros() as u64
}

/// What this node's radio can do, from the adapter the daemon opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalCaps {
    /// Bit 0..4 = 5/10/20/40/80 MHz.
    pub widths: u8,
    pub ldpc: bool,
    pub stbc: bool,
    pub max_nss: u8,
    /// Typical (or last measured) retune time, microseconds.
    pub hop_us: u32,
}

/// One decoded RadioCaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadioCaps {
    pub flags: u8,
    pub widths: u8,
    pub ldpc: bool,
    pub stbc: bool,
    pub max_nss: u8,
    pub hop_us: u32,
    pub device_id_hash: [u8; 8],
    pub tsf_us: u64,
}

impl RadioCaps {
    /// The advertisement of `local` with no switch pending.
    pub fn advertise(local: &LocalCaps, device_id_hash: [u8; 8], tsf_us: u64) -> Self {
        Self {
            flags: 0,
            widths: local.widths,
            ldpc: local.ldpc,
            stbc: local.stbc,
            max_nss: local.max_nss,
            hop_us: local.hop_us,
            device_id_hash,
            tsf_us,
        }
    }

    /// This advertisement announcing (or echoing) a pending switch to
    /// `width_mhz`: the pending flag set and only that width's bit.
    pub fn switching_to(mut self, width_mhz: u8) -> Self {
        if let Some(bit) = width_bit(width_mhz) {
            self.flags |= FLAG_SWITCH_PENDING;
            self.widths = bit;
        }
        self
    }

    /// The width a pending switch targets, `None` when none is pending.
    pub fn pending_width(&self) -> Option<u8> {
        if self.flags & FLAG_SWITCH_PENDING == 0 {
            return None;
        }
        width_of_bit(self.widths)
    }
}

/// Build a signed 46-byte RadioCaps.
///
/// Layout:
///   [0..4]   magic "ADRC"
///   [4]      version = 1
///   [5]      flags
///   [6]      widths (bit 0..4 = 5/10/20/40/80 MHz)
///   [7]      ldpc (0/1)
///   [8]      stbc (0/1)
///   [9]      max_nss
///   [10..14] hop_us, big-endian u32
///   [14..22] device_id_hash
///   [22..30] tsf_us, big-endian u64
///   [30..46] HMAC-SHA256 of bytes [0..30] under the pair key, first 16 bytes
pub fn build_radio_caps(c: &RadioCaps, pair_key: &[u8; 32]) -> [u8; RADIO_CAPS_LEN] {
    let mut pkt = [0u8; RADIO_CAPS_LEN];
    pkt[0..4].copy_from_slice(RADIO_CAPS_MAGIC);
    pkt[4] = RADIO_CAPS_VERSION;
    pkt[5] = c.flags;
    pkt[6] = c.widths;
    pkt[7] = u8::from(c.ldpc);
    pkt[8] = u8::from(c.stbc);
    pkt[9] = c.max_nss;
    pkt[10..14].copy_from_slice(&c.hop_us.to_be_bytes());
    pkt[14..22].copy_from_slice(&c.device_id_hash);
    pkt[22..30].copy_from_slice(&c.tsf_us.to_be_bytes());
    let sig = sign(&pkt[..SIGNED_LEN], pair_key);
    pkt[SIGNED_LEN..].copy_from_slice(&sig[..RADIO_CAPS_LEN - SIGNED_LEN]);
    pkt
}

/// Verify and decode a RadioCaps. `None` on bad length, magic, version or HMAC.
pub fn parse_radio_caps(pkt: &[u8], pair_key: &[u8; 32]) -> Option<RadioCaps> {
    if pkt.len() != RADIO_CAPS_LEN || &pkt[0..4] != RADIO_CAPS_MAGIC {
        return None;
    }
    if pkt[4] != RADIO_CAPS_VERSION {
        return None;
    }
    let sig = sign(&pkt[..SIGNED_LEN], pair_key);
    if sig[..RADIO_CAPS_LEN - SIGNED_LEN] != pkt[SIGNED_LEN..] {
        return None;
    }
    Some(RadioCaps {
        flags: pkt[5],
        widths: pkt[6],
        ldpc: pkt[7] != 0,
        stbc: pkt[8] != 0,
        max_nss: pkt[9],
        hop_us: u32::from_be_bytes(pkt[10..14].try_into().expect("4 bytes")),
        device_id_hash: pkt[14..22].try_into().expect("8 bytes"),
        tsf_us: u64::from_be_bytes(pkt[22..30].try_into().expect("8 bytes")),
    })
}

/// The PHY settings the data plane runs toward the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkPhy {
    pub width_mhz: u8,
    pub ldpc: bool,
    pub stbc: bool,
}

impl LinkPhy {
    /// What every node runs when no peer advertisement is fresh.
    pub const BASELINE: Self = Self {
        width_mhz: BASELINE_WIDTH_MHZ,
        ldpc: false,
        stbc: false,
    };
}

/// The coding features both ends advertise (LDPC, STBC), at `width_mhz`.
/// Baseline when the peer advertisement is not fresh.
pub fn negotiate(local: &LocalCaps, peer: Option<&RadioCaps>, width_mhz: u8) -> LinkPhy {
    match peer {
        None => LinkPhy::BASELINE,
        Some(p) => LinkPhy {
            width_mhz,
            ldpc: local.ldpc && p.ldpc,
            stbc: local.stbc && p.stbc,
        },
    }
}

/// Whether both ends support `width_mhz`.
pub fn width_shared(local: &LocalCaps, peer: &RadioCaps, width_mhz: u8) -> bool {
    width_bit(width_mhz).is_some_and(|b| local.widths & b != 0 && peer.widths & b != 0)
}

/// The peer's last verified advertisement, shared between the control-plane
/// listener that hears it and the task that acts on it.
#[derive(Debug)]
pub struct CapsExchange {
    own_hash: [u8; 8],
    peer: Mutex<Option<(RadioCaps, Instant, u64)>>,
    /// Keyed hopping is moving the radio: the coordinated hop stands down.
    keyed_active: std::sync::atomic::AtomicBool,
}

/// The exchange of this node, identified by its device id.
impl Default for CapsExchange {
    fn default() -> Self {
        Self::new(&ados_protocol::identity::device_id(None))
    }
}

impl CapsExchange {
    pub fn new(device_id: &str) -> Self {
        Self {
            own_hash: device_id_hash(device_id),
            peer: Mutex::new(None),
            keyed_active: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Whether keyed hopping is moving the radio now.
    pub fn keyed_active(&self) -> bool {
        self.keyed_active.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_keyed_active(&self, on: bool) {
        self.keyed_active
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// This node's sender identity.
    pub fn own_hash(&self) -> [u8; 8] {
        self.own_hash
    }

    /// Record a verified advertisement heard at `now`. A copy of this node's
    /// own frame (a loopback race can deliver it) is dropped: returns `false`.
    pub fn observe(&self, caps: RadioCaps, now: Instant) -> bool {
        if caps.device_id_hash == self.own_hash {
            return false;
        }
        let local_us = slot_clock_us_at(now);
        *self.peer.lock().unwrap_or_else(|e| e.into_inner()) = Some((caps, now, local_us));
        true
    }

    /// The peer's advertisement if heard within [`CAPS_FRESH`] of `now`.
    pub fn peer_fresh(&self, now: Instant) -> Option<RadioCaps> {
        self.peer_entry(now).map(|(c, _)| c)
    }

    /// The peer's slot clock minus ours, from its last fresh advertisement
    /// (the link latency, a few milliseconds at most, is not removed).
    pub fn peer_clock_offset_us(&self, now: Instant) -> Option<i64> {
        self.peer_entry(now)
            .map(|(c, local_us)| c.tsf_us as i64 - local_us as i64)
    }

    fn peer_entry(&self, now: Instant) -> Option<(RadioCaps, u64)> {
        let g = self.peer.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref()
            .filter(|(_, at, _)| now.saturating_duration_since(*at) <= CAPS_FRESH)
            .map(|(c, _, local_us)| (*c, *local_us))
    }
}

#[cfg(test)]
#[path = "caps_tests.rs"]
mod tests;
