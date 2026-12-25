//! Receive side of one plane: 802.11 frames (or forwarded wfb packets) in,
//! payloads out.
//!
//! A receiver holds at most one session. A session packet that opens with the
//! receiver's key pair, names this plane's channel id, carries an acceptable
//! epoch and valid FEC parameters is accepted; a new session key resets the
//! reorder window. Repeats of the accepted packet are counted without being
//! opened again. Data fragments are authenticated with the session key and fed
//! to the reorder window.
//!
//! A session packet authenticates its sender but not its age, so a recorded
//! one opens as well as a live one. Two rules keep recordings out: an epoch
//! below the highest accepted one is refused, and so is a session key this
//! receiver already moved on from. The epoch floor survives a restart through
//! [`RxConfig::epoch_floor`]. An epoch equal to the floor is accepted: the
//! transmitter may still be running the session that set it.

use std::collections::HashSet;

use crate::crypto::{self, SessionBox, SESSION_KEY_LEN};
use crate::frame;
use crate::keys::KeyPair;
use crate::ring::Ring;
use crate::session::{self, SESSION_PACKET_LEN};
use crate::stats::{RxStats, SessionInfo};
use crate::wire::{
    AEAD_TAG_LEN, BLOCK_HEADER_LEN, FEC_VDM_RS, MAX_BLOCK_IDX, MAX_FORWARDER_PACKET_SIZE,
    MAX_SESSION_PACKET_SIZE, PACKET_DATA, PACKET_HEADER_LEN, PACKET_SESSION,
};

/// Static configuration of one receiving plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxConfig {
    /// 24-bit link id; higher bits are ignored.
    pub link_id: u32,
    pub radio_port: u8,
    /// Sessions with a lower epoch are refused: the last [`WfbRx::epoch`] of
    /// this plane's previous run, or 0 when none is known, which accepts
    /// whichever authentic session is heard first.
    pub epoch_floor: u64,
}

/// Radio metadata of one received frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RxMeta {
    /// Per-chain signal; `i8::MIN` marks a chain without a measurement.
    pub rssi_dbm: [i8; 2],
    pub snr_db: [i8; 2],
    /// Receiving adapter, for per-adapter statistics.
    pub adapter: u32,
    /// Chip timestamp of the frame.
    pub tsf_us: u64,
}

/// Receiver of one plane.
pub struct WfbRx {
    channel_id: u32,
    sbox: SessionBox,
    /// The highest epoch accepted so far.
    epoch: u64,
    session_key: Option<[u8; SESSION_KEY_LEN]>,
    /// Keys replaced by a later session of the same `epoch`. Older epochs are
    /// refused as such, so the set empties whenever the epoch rises.
    retired: HashSet<[u8; SESSION_KEY_LEN]>,
    /// The last accepted session packet, to skip identical repeats.
    last_session: Vec<u8>,
    ring: Option<Ring>,
    /// Decrypt buffer; swapped into the reorder window on success.
    plain: Vec<u8>,
    stats: RxStats,
}

impl WfbRx {
    pub fn new(cfg: RxConfig, kp: &KeyPair) -> Self {
        Self {
            channel_id: frame::channel_id(cfg.link_id, cfg.radio_port),
            sbox: SessionBox::new(&kp.secret, &kp.peer_public),
            epoch: cfg.epoch_floor,
            session_key: None,
            retired: HashSet::new(),
            last_session: Vec::new(),
            ring: None,
            plain: Vec::new(),
            stats: RxStats::default(),
        }
    }

    /// Channel id this receiver accepts.
    pub fn channel_id(&self) -> u32 {
        self.channel_id
    }

    /// The highest epoch accepted so far, the floor for this plane's next run.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Handles one received MPDU (802.11 header included, no FCS). Frames of
    /// other channels are ignored without being counted.
    pub fn on_frame(&mut self, mpdu: &[u8], meta: &RxMeta, out: &mut Vec<Vec<u8>>) {
        if let Some(packet) = frame::wfb_payload(mpdu, self.channel_id) {
            self.process(packet, meta, out);
        }
    }

    /// Handles one wfb packet whose 802.11 header was already stripped and
    /// checked, as forwarded by a relay.
    pub fn on_forwarded(&mut self, raw_fragment: &[u8], meta: &RxMeta, out: &mut Vec<Vec<u8>>) {
        self.process(raw_fragment, meta, out);
    }

    pub fn stats(&self) -> RxStats {
        self.stats.clone()
    }

    /// The counters without a copy, for per-frame checks.
    pub fn stats_ref(&self) -> &RxStats {
        &self.stats
    }

    fn process(&mut self, packet: &[u8], meta: &RxMeta, out: &mut Vec<Vec<u8>>) {
        self.stats.packets_all += 1;
        self.stats.bytes_all += packet.len() as u64;
        let Some(&kind) = packet.first() else {
            return;
        };
        if packet.len() > MAX_FORWARDER_PACKET_SIZE {
            self.stats.packets_bad += 1;
            return;
        }
        match kind {
            PACKET_DATA => self.on_data(packet, meta, out),
            PACKET_SESSION => self.on_session(packet),
            _ => self.stats.packets_bad += 1,
        }
    }

    fn on_session(&mut self, packet: &[u8]) {
        if packet.len() < SESSION_PACKET_LEN || packet.len() > MAX_SESSION_PACKET_SIZE {
            self.stats.packets_bad += 1;
            return;
        }
        if packet == self.last_session.as_slice() {
            self.stats.session_packets += 1;
            return;
        }
        let Ok(data) = session::open(packet, &self.sbox, &mut self.plain) else {
            self.stats.decrypt_errors += 1;
            return;
        };
        let acceptable = data.epoch >= self.epoch
            && !self.retired.contains(&data.session_key)
            && data.channel_id == self.channel_id
            && data.fec_type == FEC_VDM_RS
            && data.fec_k >= 1
            && data.fec_k <= data.fec_n;
        if !acceptable {
            self.stats.decrypt_errors += 1;
            return;
        }
        if self.session_key != Some(data.session_key) {
            let Ok(ring) = Ring::new(data.fec_k, data.fec_n) else {
                self.stats.decrypt_errors += 1;
                return;
            };
            if data.epoch > self.epoch {
                self.epoch = data.epoch;
                self.retired.clear();
            } else if let Some(old) = self.session_key {
                self.retired.insert(old);
            }
            self.session_key = Some(data.session_key);
            self.ring = Some(ring);
            self.stats.session = Some(SessionInfo {
                epoch: data.epoch,
                fec_k: data.fec_k,
                fec_n: data.fec_n,
            });
        }
        self.stats.session_packets += 1;
        self.last_session.clear();
        self.last_session.extend_from_slice(packet);
    }

    fn on_data(&mut self, packet: &[u8], meta: &RxMeta, out: &mut Vec<Vec<u8>>) {
        if packet.len() < BLOCK_HEADER_LEN + AEAD_TAG_LEN + PACKET_HEADER_LEN {
            self.stats.packets_bad += 1;
            return;
        }
        let (Some(key), Some(ring)) = (self.session_key.as_ref(), self.ring.as_mut()) else {
            self.stats.decrypt_errors += 1;
            return;
        };
        let (header, sealed) = packet.split_at(BLOCK_HEADER_LEN);
        let mut nonce = [0u8; 8];
        nonce.copy_from_slice(&header[1..]);
        if crypto::aead_open(key, &nonce, header, sealed, &mut self.plain).is_err() {
            self.stats.decrypt_errors += 1;
            return;
        }
        self.stats.packets_received += 1;
        self.stats
            .log_signal(meta.adapter, &meta.rssi_dbm, &meta.snr_db);

        let nonce = u64::from_be_bytes(nonce);
        let block_idx = nonce >> 8;
        let fragment_idx = (nonce & 0xff) as usize;
        if block_idx > MAX_BLOCK_IDX || fragment_idx >= ring.n() {
            self.stats.packets_bad += 1;
            return;
        }
        ring.push(
            block_idx,
            fragment_idx,
            &mut self.plain,
            &mut self.stats,
            out,
        );
    }
}
