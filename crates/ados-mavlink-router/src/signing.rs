//! Agent-held MAVLink 2 signing (`mavlink.agent_signing`, default off).
//!
//! An FC that enforces signing drops unsigned frames on every link but its USB
//! port. When the operator lets the agent hold the key, the control plane
//! stores it in the node's key file ([`ados_protocol::mavlink_signing`]) and
//! this module signs, with link id [`AGENT_LINK_ID`], the unsigned frames this
//! node produces: the router's own (heartbeat, stream intervals, the parameter
//! sweep, swarm setpoints), the control front's and the pilot's. A frame that
//! arrives signed is never touched, and neither is an unsigned one from any
//! other client: signing it would lend the node's authority to whoever sent it.
//!
//! Frames are signed under the FC writer lock, so the timestamps on the wire
//! rise across every producer. The timestamp (10 µs units since 2015-01-01
//! UTC) must never repeat or go backwards for a key, or the FC rejects the
//! frames as replays. It is persisted every [`PERSIST_INTERVAL`] and at
//! shutdown, and a restart starts at `max(persisted + 1_000_000, now)`, ten
//! seconds past anything the last run could have used.
//!
//! A new key is first a pending one: the current key signs until a frame from
//! the FC verifies under the pending key ([`AgentSigning::observe`]).

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ados_protocol::mavlink::ardupilotmega::MavMessage;
use ados_protocol::mavlink::{
    frame_checksum_ok, is_signed, msg_id, Frames, Message, CHECKSUM_LEN, IFLAG_SIGNED,
    SIGNATURE_LEN, STX_V2,
};
use ados_protocol::mavlink_signing::{signature, signed_with, Key, NodeKeys, KEY_FILE};

/// Where the control plane stores the agent-held key.
pub const DEFAULT_KEY_PATH: &str = "/etc/ados/mavlink-signing.key";
/// Where the last-used signing timestamp is persisted.
pub const DEFAULT_TS_PATH: &str = "/var/lib/ados/mavlink-signing-ts";
/// The MAVLink signing link id agent-originated frames carry.
pub const AGENT_LINK_ID: u8 = 2;
/// How often the timestamp is persisted and the key file re-read.
pub const PERSIST_INTERVAL: Duration = Duration::from_secs(10);
/// The restart margin over the persisted timestamp: ten seconds in 10 µs units.
pub const RESTART_MARGIN: u64 = 1_000_000;

const EPOCH_2015_UNIX_SECONDS: u64 = 1_420_070_400;
const MSG_HEARTBEAT: u32 = 0;
const MSG_SETUP_SIGNING: u32 = 256;

/// The signing clock now: 10 µs units since 2015-01-01 UTC.
pub fn now_10us(now: SystemTime) -> u64 {
    let unix = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let since = unix.saturating_sub(Duration::from_secs(EPOCH_2015_UNIX_SECONDS));
    u64::try_from(since.as_micros() / 10).unwrap_or(u64::MAX)
}

/// The first timestamp a starting process may use.
pub fn start_timestamp(persisted: Option<u64>, now: u64) -> u64 {
    persisted.map_or(now, |p| p.saturating_add(RESTART_MARGIN).max(now))
}

fn x25(bytes: &[u8], extra: u8) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in bytes.iter().chain(std::iter::once(&extra)) {
        let mut tmp = b ^ (crc & 0xFF) as u8;
        tmp ^= tmp << 4;
        crc = (crc >> 8) ^ (u16::from(tmp) << 8) ^ (u16::from(tmp) << 3) ^ (u16::from(tmp) >> 4);
    }
    crc
}

/// Whether `frame` can be signed: an intact, unsigned MAVLink 2 frame of a
/// message in the dialect. The checksum covers the signed flag, and one
/// outside the dialect cannot be recomputed.
fn signable(frame: &[u8]) -> bool {
    frame.first() == Some(&STX_V2) && frame.get(2) == Some(&0) && frame_checksum_ok(frame)
}

/// Append `frame` (a [`signable`] one) to `out`, signed: the signed flag set,
/// the checksum recomputed over the changed header, then `link_id`, the 48-bit
/// `timestamp` and the [`signature`] of all of it.
fn push_signed(out: &mut Vec<u8>, frame: &[u8], key: &Key, link_id: u8, timestamp: u64) {
    let at = out.len();
    let crc_at = at + frame.len() - CHECKSUM_LEN;
    out.extend_from_slice(frame);
    out[at + 2] |= IFLAG_SIGNED;
    let extra = MavMessage::extra_crc(msg_id(frame).unwrap_or_default());
    let crc = x25(&out[at + 1..crc_at], extra);
    out[crc_at..].copy_from_slice(&crc.to_le_bytes());
    out.push(link_id);
    out.extend_from_slice(&timestamp.to_le_bytes()[..6]);
    let hash = signature(key, &out[at..]);
    out.extend_from_slice(&hash);
}

fn is_setup_signing(frame: &[u8]) -> bool {
    msg_id(frame) == Some(MSG_SETUP_SIGNING)
}

/// `data` without its `SETUP_SIGNING` frames; borrowed unchanged when it has
/// none. The message carries the key in clear and is meant for the FC alone,
/// so it is never handed to another client.
pub fn strip_setup(data: &[u8]) -> Cow<'_, [u8]> {
    if !Frames::new(data).any(is_setup_signing) {
        return Cow::Borrowed(data);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut frames = Frames::new(data);
    for frame in frames.by_ref().filter(|f| !is_setup_signing(f)) {
        out.extend_from_slice(frame);
    }
    out.extend_from_slice(frames.rest());
    Cow::Owned(out)
}

#[derive(Default)]
struct Inner {
    keys: NodeKeys,
    /// The current key was the pending one until the FC proved it, and the key
    /// file does not say so yet.
    proven_unsaved: bool,
    /// The FC's last signed HEARTBEAT verified under no key held here.
    foreign: bool,
    /// The last timestamp used; `None` until the first key load seeds it.
    ts: Option<u64>,
    persisted: Option<u64>,
}

/// The router's signing state.
pub struct AgentSigning {
    enabled: bool,
    key_path: PathBuf,
    ts_path: PathBuf,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for AgentSigning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentSigning")
            .field("state", &self.state())
            .finish()
    }
}

impl AgentSigning {
    /// Signing state for `enabled` (`mavlink.agent_signing`), reading the key
    /// and timestamp at the given paths. Touches no file until [`Self::refresh`].
    pub fn new(enabled: bool, key_path: PathBuf, ts_path: PathBuf) -> Self {
        Self {
            enabled,
            key_path,
            ts_path,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Signing state at the on-node paths: the key beside the agent config
    /// (`ADOS_CONFIG`'s directory, as the control plane writes it, else
    /// [`DEFAULT_KEY_PATH`]) and the timestamp at [`DEFAULT_TS_PATH`].
    pub fn from_config(enabled: bool) -> Self {
        let key_path = ados_protocol::paths::config_path()
            .parent()
            .map(|d| d.join(KEY_FILE))
            .unwrap_or_else(|| DEFAULT_KEY_PATH.into());
        Self::new(enabled, key_path, DEFAULT_TS_PATH.into())
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The `agent_signing` status extra: `off`, `active` or `no_key`.
    pub fn state(&self) -> &'static str {
        if !self.enabled {
            "off"
        } else if self.inner().keys.current.is_some() {
            "active"
        } else {
            "no_key"
        }
    }

    /// Whether this node's frames are being signed with a key the FC is not
    /// known to have replaced.
    pub fn accepted(&self) -> bool {
        let inner = self.inner();
        self.enabled && inner.keys.current.is_some() && !inner.foreign
    }

    /// Re-read the key file: a new key is picked up, a deleted one stops
    /// signing. The first load seeds the timestamp from the persisted one. A
    /// key the FC proved since the last read is stored first.
    pub fn refresh(&self, now: SystemTime) {
        if !self.enabled {
            return;
        }
        let mut inner = self.inner();
        let mut disk = NodeKeys::load(&self.key_path);
        // With no pending key left on disk the control plane has settled the
        // file itself, by storing the proven key or by deleting it.
        if inner.proven_unsaved && disk.pending.is_some() && disk.current != inner.keys.current {
            disk.current = inner.keys.current;
            disk.pending = disk.pending.filter(|p| Some(*p) != disk.current);
            if let Err(e) = disk.save(&self.key_path) {
                tracing::warn!(error = %e, "agent_signing_key_store_failed");
                return;
            }
        }
        inner.proven_unsaved = false;
        if inner.keys != disk {
            inner.foreign = false;
            inner.keys = disk;
        }
        if inner.keys != NodeKeys::default() && inner.ts.is_none() {
            let persisted = read_ts(&self.ts_path);
            inner.ts = Some(start_timestamp(persisted, now_10us(now)));
            inner.persisted = persisted;
        }
    }

    /// Judge the held keys by one frame from the FC. A signature that verifies
    /// under the pending key proves the FC took it: it signs from here on.
    pub fn observe(&self, frame: &[u8]) {
        if !self.enabled || !is_signed(frame) {
            return;
        }
        let heartbeat = msg_id(frame) == Some(MSG_HEARTBEAT);
        let mut inner = self.inner();
        // With one key held there is nothing to choose between, so one frame a
        // second is enough.
        if inner.keys.pending.is_none() && !heartbeat {
            return;
        }
        let proves = |key: Option<Key>| key.is_some_and(|k| signed_with(frame, &k));
        if proves(inner.keys.current) {
            inner.foreign = false;
        } else if proves(inner.keys.pending) {
            inner.keys.current = inner.keys.pending.take();
            inner.proven_unsaved = true;
            inner.foreign = false;
            tracing::info!("agent_signing_pending_key_in_use");
        } else if heartbeat && !inner.foreign {
            inner.foreign = inner.keys.current.is_some();
            if inner.foreign {
                tracing::warn!("agent_signing_fc_signs_with_another_key");
            }
        }
    }

    /// `data`, a write this node produced, with every unsigned frame in it
    /// signed; borrowed unchanged when no key is held or nothing in it can be
    /// signed. Frames that carry a signature, and bytes that are no whole
    /// frame, stay as they are.
    pub fn sign<'a>(&self, data: &'a [u8]) -> Cow<'a, [u8]> {
        self.sign_at(data, SystemTime::now())
    }

    /// [`Self::sign`] at a given wall clock.
    pub fn sign_at<'a>(&self, data: &'a [u8], now: SystemTime) -> Cow<'a, [u8]> {
        if !self.enabled {
            return Cow::Borrowed(data);
        }
        let signed = self.sign_frames(data, now);
        // The control plane stages a key before it sends it: have both keys at
        // hand when the FC answers with the new one.
        if Frames::new(data).any(is_setup_signing) {
            self.refresh(now);
        }
        signed
    }

    fn sign_frames<'a>(&self, data: &'a [u8], now: SystemTime) -> Cow<'a, [u8]> {
        let mut inner = self.inner();
        let Some(key) = inner.keys.current else {
            return Cow::Borrowed(data);
        };
        let count = Frames::new(data).filter(|f| signable(f)).count();
        if count == 0 {
            return Cow::Borrowed(data);
        }
        let mut out = Vec::with_capacity(data.len() + count * SIGNATURE_LEN);
        let mut frames = Frames::new(data);
        for frame in frames.by_ref() {
            if signable(frame) {
                let ts = inner.ts.map_or(0, |t| t + 1).max(now_10us(now));
                push_signed(&mut out, frame, &key, AGENT_LINK_ID, ts);
                inner.ts = Some(ts);
            } else {
                out.extend_from_slice(frame);
            }
        }
        out.extend_from_slice(frames.rest());
        Cow::Owned(out)
    }

    /// Persist the last-used timestamp when it moved since the last write.
    pub fn persist(&self) {
        let (ts, persisted) = {
            let inner = self.inner();
            (inner.ts, inner.persisted)
        };
        let Some(ts) = ts.filter(|t| Some(*t) != persisted) else {
            return;
        };
        if let Some(dir) = self.ts_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match ados_protocol::sidecar::write_atomic(&self.ts_path, ts.to_string().as_bytes(), 0o600)
        {
            Ok(()) => self.inner().persisted = Some(ts),
            Err(e) => tracing::warn!(error = %e, "agent_signing_ts_persist_failed"),
        }
    }
}

fn read_ts(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests;
