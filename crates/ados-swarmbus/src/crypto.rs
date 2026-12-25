//! The swarm bus payload seal: ChaCha20-Poly1305 under one fleet-wide key.
//!
//! ## Why one symmetric key for the whole fleet
//!
//! Every drone must be able to decrypt every *other* drone's beacon — that is the
//! definition of a decentralized bus, and it is what makes the neighbour table
//! work with the ground station powered off. Per-drone keys would forbid it. A
//! fleet is therefore one trust domain, and the beacon plane is keyed off the one
//! secret both rigs already hold byte-identically.
//!
//! ## Which file the key comes from
//!
//! **`/etc/drone.key`, never `tx.key` or `rx.key`.** This is a mistake already
//! made once in this codebase and documented as a hard constraint in
//! `ados-groundlink/src/presence.rs`: `tx.key` and `rx.key` are the two
//! *different* halves of the wfb-ng crypto_box pair (the drone keeps one, the
//! ground station the other), so a symmetric key derived from "the wfb key"
//! diverges across the two rigs and every frame is silently dropped at the far
//! end. The bind protocol delivers `/etc/drone.key` byte-for-byte to both sides,
//! which makes it the only shared-content key on disk and the only correct source.
//!
//! ## Nonces
//!
//! 8 random bytes drawn once per process, then a 4-byte little-endian counter.
//! Nonce reuse under a shared key is the one catastrophic failure mode of this
//! construction, so the budget is worth stating: with 24 nodes the birthday
//! probability of two of them drawing the same 8-byte prefix is about 1.5e-17, and
//! the counter allows 2^32 transmissions per process — 68 years at the 2 Hz beacon
//! rate. A restart draws a fresh prefix, so a reboot cannot replay a nonce either.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::frame::SwarmFrameKind;

/// The swarm payload wire version, in the first plaintext byte.
pub const SWARM_WIRE_VERSION: u8 = 2;

/// Nonce length for ChaCha20-Poly1305.
pub const NONCE_LEN: usize = 12;

/// Poly1305 tag length.
pub const TAG_LEN: usize = 16;

/// Plaintext bytes ahead of the body: version, then kind.
pub const PLAINTEXT_HEADER_LEN: usize = 2;

/// Total payload overhead a body carries on the wire.
pub const PAYLOAD_OVERHEAD: usize = NONCE_LEN + PLAINTEXT_HEADER_LEN + TAG_LEN;

/// Length of the per-process random prefix at the head of every nonce.
pub const NONCE_PREFIX_LEN: usize = 8;

/// Domain separation for the swarm-bus key. Distinct from the hop supervisor's
/// `ados/wfb/hop/v2\n` so the same `/etc/drone.key` yields two unrelated keys and
/// a compromise of one plane does not hand over the other.
const KEY_DERIVATION: &[u8] = b"ados/swarm/v1\n";

/// Pre-bind fallback, identical on both rigs so a beacon emitted before bind is
/// still readable rather than being an unexplained bad-tag storm.
const KEY_COLD_START: &[u8] = b"ados/swarm/v1/cold-start";

/// Why a received payload was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// Shorter than the fixed overhead — it cannot contain a nonce and a tag.
    TooShort,
    /// The Poly1305 tag did not verify: a different fleet key, a corrupted frame,
    /// or a forgery. Indistinguishable by design, and all three are counted the
    /// same way.
    BadTag,
    /// Authenticated, but a payload version this build does not implement.
    BadVersion(u8),
    /// Authenticated, but a frame kind this build does not know.
    UnknownKind(u8),
}

impl std::fmt::Display for SealError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooShort => write!(f, "payload shorter than the seal overhead"),
            Self::BadTag => write!(f, "poly1305 tag did not verify"),
            Self::BadVersion(v) => write!(f, "unsupported swarm payload version {v}"),
            Self::UnknownKind(k) => write!(f, "unknown swarm frame kind {k}"),
        }
    }
}

impl std::error::Error for SealError {}

/// Derive the 32-byte fleet key by SHA-256 over a domain string plus the 64-byte
/// `/etc/drone.key` shared secret, matching the construction
/// `ados_link_model::hop::derive_pair_key` uses for the presence beacon.
///
/// `None` selects the cold-start constant, which both rigs compute identically
/// before bind.
pub fn derive_fleet_key(drone_key: Option<&[u8]>) -> [u8; 32] {
    let mut h = Sha256::new();
    match drone_key {
        Some(key) => {
            h.update(KEY_DERIVATION);
            h.update(key);
        }
        None => h.update(KEY_COLD_START),
    }
    h.finalize().into()
}

/// The fleet key derived from the shared-key file at `path`: the bound key, the
/// cold-start constant on a node that has never been bound (no key file), or
/// `None` when a key file exists but cannot be read or is not a whole key. The
/// read rule lives in [`ados_link_model::keys::load_shared_key_at`].
///
/// Returns whether a bound key was found beside the key itself, so a caller can
/// report which of the two the bus is running under.
pub fn fleet_key_at(path: &Path) -> Option<([u8; 32], bool)> {
    match ados_link_model::keys::load_shared_key_at(path) {
        ados_link_model::keys::SharedKey::Bound(shared) => {
            Some((derive_fleet_key(Some(&shared)), true))
        }
        ados_link_model::keys::SharedKey::Absent => Some((derive_fleet_key(None), false)),
        ados_link_model::keys::SharedKey::Unavailable(reason) => {
            tracing::error!(%reason, "swarm_fleet_key_unavailable: key file unreadable");
            None
        }
    }
}

/// Follows the shared-key file so a running bus picks up a bind or a pair.
///
/// The key file is rewritten at runtime (by the bind sequence and by the ground
/// station's pair route), long after this service started. A bus that resolved
/// its key once at startup would keep sealing under the old one, and every peer
/// on the new key would count its beacons as bad tags. The service polls this on
/// a fixed cadence and rebuilds its cipher whenever [`FleetKeyWatch::poll`]
/// reports a change.
///
/// Once a bound key has been loaded it is never replaced by the cold-start
/// constant: a read failure, a half-written rewrite or a briefly absent file
/// keeps the last bound key. Downgrading would hand the bus to a key anyone can
/// compute from the public source.
#[derive(Debug)]
pub struct FleetKeyWatch {
    path: PathBuf,
    key: [u8; 32],
    bound: bool,
}

impl FleetKeyWatch {
    /// Start watching the shared-key file at `path`, reading it now. `None`
    /// when the file exists but cannot be read: the bus must not start.
    pub fn new(path: impl Into<PathBuf>) -> Option<Self> {
        let path = path.into();
        let (key, bound) = fleet_key_at(&path)?;
        log_key_source(&path, bound);
        Some(Self { path, key, bound })
    }

    /// The key the bus should be running under now.
    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }

    /// Whether the bus runs under a bound key rather than the cold-start one.
    pub fn bound(&self) -> bool {
        self.bound
    }

    /// Re-read the key file. Returns the new key when it differs from the one
    /// last reported, `None` when nothing changed or the read must be ignored.
    pub fn poll(&mut self) -> Option<[u8; 32]> {
        let (key, bound) = fleet_key_at(&self.path)?;
        if self.bound && !bound {
            tracing::warn!(
                path = %self.path.display(),
                "swarm_fleet_key_missing: keeping the bound key"
            );
            return None;
        }
        if key == self.key {
            return None;
        }
        log_key_source(&self.path, bound);
        self.key = key;
        self.bound = bound;
        Some(key)
    }
}

fn log_key_source(path: &Path, bound: bool) {
    if bound {
        tracing::info!(path = %path.display(), "swarm_fleet_key_loaded");
    } else {
        tracing::warn!(
            path = %path.display(),
            "swarm_fleet_key_unbound: running on the cold-start key"
        );
    }
}

/// The cleartext nonce at the head of a sealed payload, split into the sender's
/// per-process prefix and its transmission counter.
///
/// Only meaningful once [`SwarmCipher::open`] has accepted the payload: the tag
/// verifies under exactly this nonce, so an authenticated frame's nonce is the one
/// its sender chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderNonce {
    /// Drawn at random once per sender process; identifies one run of one node.
    pub prefix: [u8; NONCE_PREFIX_LEN],
    /// Advances by one on every frame that sender seals.
    pub counter: u32,
}

impl SenderNonce {
    /// Read the nonce off the front of a sealed payload, or `None` when the
    /// payload is too short to carry one.
    pub fn from_wire(wire: &[u8]) -> Option<Self> {
        let nonce = wire.get(..NONCE_LEN)?;
        let mut prefix = [0u8; NONCE_PREFIX_LEN];
        prefix.copy_from_slice(&nonce[..NONCE_PREFIX_LEN]);
        let counter = u32::from_le_bytes([nonce[8], nonce[9], nonce[10], nonce[11]]);
        Some(Self { prefix, counter })
    }
}

/// Seals and opens swarm payloads under one fleet key.
///
/// Shared by the transmit and receive halves of the bus (`&self` throughout, the
/// nonce counter being atomic), so both use the same key material and neither can
/// be given a stale one.
pub struct SwarmCipher {
    cipher: ChaCha20Poly1305,
    /// Per-process random nonce prefix; see the module docs for the reuse budget.
    /// It doubles as this node's identity on the bus: a frame opening with it is
    /// our own transmission looped back by the monitor interface.
    prefix: [u8; NONCE_PREFIX_LEN],
    counter: AtomicU32,
}

impl SwarmCipher {
    /// Build a cipher over `key`, drawing a fresh random nonce prefix.
    ///
    /// A failure of the OS random source falls back to deriving the prefix from
    /// the key and the wall clock. That is weaker than random but still distinct
    /// per process start, and it beats refusing to run: a drone that cannot draw
    /// randomness must still be able to tell its neighbours where it is.
    pub fn new(key: &[u8; 32]) -> Self {
        let mut prefix = [0u8; 8];
        if getrandom::fill(&mut prefix).is_err() {
            let mut h = Sha256::new();
            h.update(b"ados/swarm/v1/nonce-prefix\n");
            h.update(key);
            h.update(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
                    .to_le_bytes(),
            );
            prefix.copy_from_slice(&h.finalize()[..8]);
            tracing::warn!("swarm_nonce_prefix_fallback: OS randomness unavailable");
        }
        Self {
            cipher: ChaCha20Poly1305::new(&Key::from(*key)),
            prefix,
            counter: AtomicU32::new(0),
        }
    }

    /// The same sender under a new fleet key: this cipher's nonce prefix and
    /// counter carry over, only the key changes.
    ///
    /// Keeping the prefix keeps this node's identity on the bus across a re-pair,
    /// so peers that re-keyed alongside it read its next beacon as the next frame
    /// of the same run instead of as a second sender on its slot. The counter
    /// continues from where it stood, so no `(prefix, counter)` pair is ever
    /// sealed twice under either key.
    pub fn rekeyed(&self, key: &[u8; 32]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new(&Key::from(*key)),
            prefix: self.prefix,
            counter: AtomicU32::new(self.counter.load(Ordering::Relaxed)),
        }
    }

    /// Whether `nonce` is one this cipher sealed: our own frame, looped back.
    pub fn is_own(&self, nonce: &SenderNonce) -> bool {
        nonce.prefix == self.prefix
    }

    /// This node's per-process nonce prefix: its identity on the bus for this run.
    pub fn sender_prefix(&self) -> [u8; NONCE_PREFIX_LEN] {
        self.prefix
    }

    /// Seal one frame: `nonce || ChaCha20-Poly1305(version || kind || body)`.
    ///
    /// The version and kind are inside the ciphertext rather than in the clear, so
    /// an observer on the channel learns nothing about which lane is active from a
    /// frame it cannot decrypt — and neither field can be tampered with to steer a
    /// receiver's dispatch.
    pub fn seal(&self, kind: SwarmFrameKind, body: &[u8]) -> Vec<u8> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        nonce_bytes[..8].copy_from_slice(&self.prefix);
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        nonce_bytes[8..].copy_from_slice(&n.to_le_bytes());

        let mut plaintext = Vec::with_capacity(PLAINTEXT_HEADER_LEN + body.len());
        plaintext.push(SWARM_WIRE_VERSION);
        plaintext.push(kind as u8);
        plaintext.extend_from_slice(body);

        // ChaCha20-Poly1305 encryption is infallible for any body this bus can
        // produce (the failure case is a plaintext beyond 2^38 bytes).
        let sealed = self
            .cipher
            .encrypt(
                &Nonce::from(nonce_bytes),
                Payload {
                    msg: &plaintext,
                    aad: &[],
                },
            )
            .expect("chacha20poly1305 encrypt cannot fail for a beacon-sized body");

        let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&sealed);
        out
    }

    /// Verify and open a received payload, returning its kind and body.
    pub fn open(&self, wire: &[u8]) -> Result<(SwarmFrameKind, Vec<u8>), SealError> {
        if wire.len() < PAYLOAD_OVERHEAD {
            return Err(SealError::TooShort);
        }
        let (nonce, sealed) = wire
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(SealError::TooShort)?;
        let plaintext = self
            .cipher
            .decrypt(
                &Nonce::from(*nonce),
                Payload {
                    msg: sealed,
                    aad: &[],
                },
            )
            .map_err(|_| SealError::BadTag)?;
        // The overhead check above guarantees at least the two header bytes.
        let version = plaintext[0];
        if version != SWARM_WIRE_VERSION {
            return Err(SealError::BadVersion(version));
        }
        let kind =
            SwarmFrameKind::from_wire(plaintext[1]).ok_or(SealError::UnknownKind(plaintext[1]))?;
        Ok((kind, plaintext[PLAINTEXT_HEADER_LEN..].to_vec()))
    }
}

#[cfg(test)]
mod tests;
