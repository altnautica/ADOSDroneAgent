//! Transmit side of one plane: payloads in, sealed and FEC-protected 802.11
//! frames out.
//!
//! Each payload becomes one data fragment (`flags | size | payload`). After
//! `k` fragments the block's `n - k` parity fragments follow, each as long as
//! the longest fragment of the block. The session packet goes out before the
//! first payload, then again whenever a payload or a `tick` finds it at least
//! one second old. With a FEC timeout set, a `tick` that finds no payload for
//! that long sends one empty block-closing fragment into an open block.

use std::time::{Duration, Instant};

use crate::crypto::{self, KeyRng, SessionBox, SESSION_KEY_LEN};
use crate::fec::{Fec, FecError};
use crate::frame::{self, FrameType};
use crate::keys::KeyPair;
use crate::session::TxSession;
use crate::stats::TxStats;
use crate::wire::{
    AEAD_TAG_LEN, BLOCK_HEADER_LEN, BLOCK_IDX_MASK, FLAG_FEC_ONLY, IEEE80211_HEADER_LEN,
    MAX_BLOCK_IDX, MAX_PAYLOAD_SIZE, PACKET_DATA, SESSION_ANNOUNCE_INTERVAL,
};

/// PHY settings for a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateSel {
    /// HT or VHT MCS index.
    pub mcs: u8,
    pub width_mhz: u8,
    pub sgi: bool,
    pub ldpc: bool,
    pub stbc: bool,
    /// VHT rate (one spatial stream) instead of HT.
    pub vht: bool,
}

/// Static configuration of one transmitting plane.
#[derive(Debug, Clone)]
pub struct TxConfig {
    /// 24-bit link id; higher bits are ignored.
    pub link_id: u32,
    pub radio_port: u8,
    pub fec_k: u8,
    pub fec_n: u8,
    /// Idle time after which an open block gets a closing fragment; 0 disables.
    pub fec_timeout_ms: u32,
    pub frame_type: FrameType,
    pub rate: RateSel,
    /// Epoch of every session of this transmitter. Receivers refuse a session
    /// below the highest epoch they accepted, so each run of a transmitter
    /// takes a higher one than the last.
    pub epoch: u64,
}

/// One frame to inject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutFrame {
    /// 802.11 header plus wfb packet, no FCS.
    pub mpdu: Vec<u8>,
    pub rate: RateSel,
}

#[derive(Debug, thiserror::Error)]
pub enum TxError {
    #[error(transparent)]
    Fec(#[from] FecError),
    #[error("operating system random source failed: {0}")]
    Random(getrandom::Error),
}

/// Header writer holding the per-frame state shared by every frame of a plane.
struct Framer {
    channel_id: u32,
    frame_type: FrameType,
    rate: RateSel,
    seq: u16,
}

impl Framer {
    fn begin(&mut self, body_len: usize) -> Vec<u8> {
        let mut mpdu = Vec::with_capacity(IEEE80211_HEADER_LEN + body_len);
        frame::write_header(&mut mpdu, self.frame_type, self.channel_id, self.seq);
        self.seq = self.seq.wrapping_add(16);
        mpdu
    }
}

/// Transmitter of one plane.
pub struct WfbTx {
    framer: Framer,
    fec_timeout: Option<Duration>,
    sbox: SessionBox,
    rng: KeyRng,
    session: TxSession,
    epoch: u64,
    fec: Fec,
    block_idx: u64,
    fragment_idx: u8,
    /// Plaintext of the data fragments of the open block, `k` slots.
    fragments: Vec<Vec<u8>>,
    parity: Vec<Vec<u8>>,
    max_packet_size: usize,
    next_announce: Option<Instant>,
    fec_deadline: Option<Instant>,
    /// Frames produced outside `push`/`tick` (by `set_fec`), handed out by the
    /// next of those calls.
    pending: Vec<OutFrame>,
    stats: TxStats,
}

impl WfbTx {
    pub fn new(cfg: TxConfig, kp: &KeyPair) -> Result<Self, TxError> {
        let rng = KeyRng::from_os().map_err(TxError::Random)?;
        Self::with_rng(cfg, kp, rng)
    }

    pub(crate) fn with_rng(cfg: TxConfig, kp: &KeyPair, mut rng: KeyRng) -> Result<Self, TxError> {
        let fec = Fec::new(cfg.fec_k, cfg.fec_n)?;
        let channel_id = frame::channel_id(cfg.link_id, cfg.radio_port);
        let sbox = SessionBox::new(&kp.secret, &kp.peer_public);
        let session =
            TxSession::start(&mut rng, &sbox, cfg.epoch, channel_id, cfg.fec_k, cfg.fec_n);
        Ok(Self {
            framer: Framer {
                channel_id,
                frame_type: cfg.frame_type,
                rate: cfg.rate,
                seq: 0,
            },
            fec_timeout: (cfg.fec_timeout_ms > 0)
                .then(|| Duration::from_millis(u64::from(cfg.fec_timeout_ms))),
            sbox,
            rng,
            session,
            epoch: cfg.epoch,
            fragments: vec![Vec::new(); fec.k()],
            parity: vec![Vec::new(); fec.n() - fec.k()],
            fec,
            block_idx: 0,
            fragment_idx: 0,
            max_packet_size: 0,
            next_announce: None,
            fec_deadline: None,
            pending: Vec::new(),
            stats: TxStats {
                sessions_started: 1,
                fec_k: cfg.fec_k,
                fec_n: cfg.fec_n,
                ..TxStats::default()
            },
        })
    }

    /// Sends one payload. Payloads longer than [`MAX_PAYLOAD_SIZE`] are cut.
    pub fn push(&mut self, payload: &[u8], out: &mut Vec<OutFrame>) {
        out.append(&mut self.pending);
        let now = Instant::now();
        self.stats.packets_in += 1;
        self.stats.bytes_in += payload.len() as u64;
        let payload = if payload.len() > MAX_PAYLOAD_SIZE {
            self.stats.packets_truncated += 1;
            &payload[..MAX_PAYLOAD_SIZE]
        } else {
            payload
        };
        if self.next_announce.is_none_or(|t| now >= t) {
            self.announce(out);
            self.next_announce = Some(now + SESSION_ANNOUNCE_INTERVAL);
        }
        self.send_packet(payload, 0, out);
        self.fec_deadline = self.fec_timeout.map(|t| now + t);
    }

    /// Periodic work: FEC timeout and session re-announcement. Call at least
    /// as often as the FEC timeout.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<OutFrame>) {
        out.append(&mut self.pending);
        if let Some(timeout) = self.fec_timeout {
            match self.fec_deadline {
                Some(deadline) if now < deadline => {}
                Some(_) => {
                    if self.send_packet(&[], FLAG_FEC_ONLY, out) {
                        self.stats.fec_timeouts += 1;
                    }
                    self.fec_deadline = Some(now + timeout);
                }
                None => self.fec_deadline = Some(now + timeout),
            }
        }
        if self.next_announce.is_some_and(|t| now >= t) {
            self.announce(out);
            self.next_announce = Some(now + SESSION_ANNOUNCE_INTERVAL);
        }
    }

    /// Switches FEC parameters: closes the open block, starts a new session
    /// and announces it `n - k + 1` times. The resulting frames are handed out
    /// by the next `push` or `tick`.
    pub fn set_fec(&mut self, k: u8, n: u8) -> Result<(), TxError> {
        let fec = Fec::new(k, n)?;
        let mut pending = std::mem::take(&mut self.pending);
        while self.send_packet(&[], FLAG_FEC_ONLY, &mut pending) {}
        self.fec = fec;
        self.fragments = vec![Vec::new(); usize::from(k)];
        self.parity = vec![Vec::new(); usize::from(n - k)];
        self.stats.fec_k = k;
        self.stats.fec_n = n;
        self.restart_session();
        for _ in 0..=(n - k) {
            self.announce(&mut pending);
        }
        self.pending = pending;
        Ok(())
    }

    /// PHY settings for subsequent frames.
    pub fn set_rate(&mut self, rate: RateSel) {
        self.framer.rate = rate;
    }

    pub fn stats(&self) -> TxStats {
        self.stats.clone()
    }

    fn restart_session(&mut self) {
        self.session = TxSession::start(
            &mut self.rng,
            &self.sbox,
            self.epoch,
            self.framer.channel_id,
            self.stats.fec_k,
            self.stats.fec_n,
        );
        self.stats.sessions_started += 1;
        self.block_idx = 0;
        self.fragment_idx = 0;
        self.max_packet_size = 0;
    }

    fn announce(&mut self, out: &mut Vec<OutFrame>) {
        let mut mpdu = self.framer.begin(self.session.packet.len());
        mpdu.extend_from_slice(&self.session.packet);
        self.stats.session_packets += 1;
        self.stats.bytes_out += mpdu.len() as u64;
        out.push(OutFrame {
            mpdu,
            rate: self.framer.rate,
        });
    }

    /// Adds one data fragment to the open block, completing the block with its
    /// parity when it reaches `k`. Returns false (sending nothing) for a
    /// block-closing fragment when no block is open.
    fn send_packet(&mut self, payload: &[u8], flags: u8, out: &mut Vec<OutFrame>) -> bool {
        if self.fragment_idx == 0 && flags & FLAG_FEC_ONLY != 0 {
            return false;
        }
        let idx = usize::from(self.fragment_idx);
        let frag = &mut self.fragments[idx];
        frag.clear();
        frag.push(flags);
        // Payloads are capped at MAX_PAYLOAD_SIZE, far below u16::MAX.
        frag.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        frag.extend_from_slice(payload);
        let frame = seal_fragment(
            &mut self.framer,
            &self.session.key,
            self.block_idx,
            self.fragment_idx,
            &self.fragments[idx],
        );
        self.stats.data_fragments += 1;
        self.stats.bytes_out += frame.mpdu.len() as u64;
        out.push(frame);
        self.max_packet_size = self.max_packet_size.max(self.fragments[idx].len());
        self.fragment_idx += 1;
        if usize::from(self.fragment_idx) < self.fec.k() {
            return true;
        }

        self.fec
            .encode(&self.fragments, &mut self.parity, self.max_packet_size)
            .expect("block buffers are sized to the code");
        while usize::from(self.fragment_idx) < self.fec.n() {
            let parity = &self.parity[usize::from(self.fragment_idx) - self.fec.k()];
            let frame = seal_fragment(
                &mut self.framer,
                &self.session.key,
                self.block_idx,
                self.fragment_idx,
                parity,
            );
            self.stats.parity_fragments += 1;
            self.stats.bytes_out += frame.mpdu.len() as u64;
            out.push(frame);
            self.fragment_idx += 1;
        }
        self.block_idx += 1;
        self.fragment_idx = 0;
        self.max_packet_size = 0;
        self.stats.blocks += 1;

        if self.block_idx > MAX_BLOCK_IDX {
            self.restart_session();
            for _ in 0..=(self.fec.n() - self.fec.k()) {
                self.announce(out);
            }
        }
        true
    }
}

/// Builds the frame of one data or parity fragment.
fn seal_fragment(
    framer: &mut Framer,
    key: &[u8; SESSION_KEY_LEN],
    block_idx: u64,
    fragment_idx: u8,
    plaintext: &[u8],
) -> OutFrame {
    let nonce = (((block_idx & BLOCK_IDX_MASK) << 8) | u64::from(fragment_idx)).to_be_bytes();
    let mut mpdu = framer.begin(BLOCK_HEADER_LEN + plaintext.len() + AEAD_TAG_LEN);
    let header_start = mpdu.len();
    mpdu.push(PACKET_DATA);
    mpdu.extend_from_slice(&nonce);
    mpdu.extend_from_slice(plaintext);
    let (head, body) = mpdu.split_at_mut(header_start + BLOCK_HEADER_LEN);
    let tag = crypto::aead_seal(key, &nonce, &head[header_start..], body);
    mpdu.extend_from_slice(&tag);
    OutFrame {
        mpdu,
        rate: framer.rate,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::PACKET_SESSION;

    pub(crate) fn rate() -> RateSel {
        RateSel {
            mcs: 1,
            width_mhz: 20,
            sgi: false,
            ldpc: false,
            stbc: false,
            vht: false,
        }
    }

    pub(crate) fn config(k: u8, n: u8, fec_timeout_ms: u32) -> TxConfig {
        TxConfig {
            link_id: 0x0a0b0c,
            radio_port: 0,
            fec_k: k,
            fec_n: n,
            fec_timeout_ms,
            frame_type: FrameType::Data,
            rate: rate(),
            epoch: 0,
        }
    }

    fn tx(k: u8, n: u8, fec_timeout_ms: u32) -> WfbTx {
        let kp = KeyPair {
            secret: [1; 32],
            peer_public: [2; 32],
        };
        WfbTx::with_rng(
            config(k, n, fec_timeout_ms),
            &kp,
            KeyRng::from_seed([3; 32]),
        )
        .unwrap()
    }

    fn kind(f: &OutFrame) -> u8 {
        f.mpdu[IEEE80211_HEADER_LEN]
    }

    #[test]
    fn first_payload_announces_then_completes_block() {
        let mut t = tx(1, 2, 0);
        let mut out = Vec::new();
        t.push(b"abc", &mut out);
        let kinds: Vec<u8> = out.iter().map(kind).collect();
        assert_eq!(kinds, [PACKET_SESSION, PACKET_DATA, PACKET_DATA]);
        // Sequence control advances by one sequence number per frame.
        let seqs: Vec<u16> = out
            .iter()
            .map(|f| u16::from_le_bytes([f.mpdu[22], f.mpdu[23]]))
            .collect();
        assert_eq!(seqs, [0, 16, 32]);
        let s = t.stats();
        assert_eq!((s.data_fragments, s.parity_fragments, s.blocks), (1, 1, 1));
    }

    #[test]
    fn fec_timeout_closes_open_block_one_fragment_at_a_time() {
        let mut t = tx(3, 4, 20);
        let mut out = Vec::new();
        t.push(b"x", &mut out);
        out.clear();
        let start = Instant::now();
        t.tick(start + Duration::from_millis(5), &mut out);
        assert!(out.is_empty());
        t.tick(start + Duration::from_millis(30), &mut out);
        assert_eq!(out.len(), 1);
        t.tick(start + Duration::from_millis(60), &mut out);
        // Third fragment completes the block: closing fragment plus parity.
        assert_eq!(out.len(), 3);
        assert_eq!(t.stats().fec_timeouts, 2);
        out.clear();
        t.tick(start + Duration::from_millis(90), &mut out);
        // No block is open, so the timeout sends nothing.
        assert!(out.is_empty());
    }

    #[test]
    fn set_fec_closes_block_and_reannounces() {
        let mut t = tx(4, 6, 0);
        let mut out = Vec::new();
        t.push(b"one", &mut out);
        out.clear();
        t.set_fec(1, 3).unwrap();
        assert!(t.set_fec(0, 3).is_err());
        t.tick(Instant::now(), &mut out);
        let kinds: Vec<u8> = out.iter().map(kind).collect();
        // 3 closing fragments, 2 parity, then 3 announcements of the new session.
        assert_eq!(&kinds[..5], &[PACKET_DATA; 5]);
        assert_eq!(&kinds[5..8], &[PACKET_SESSION; 3]);
        assert_eq!(t.stats().sessions_started, 2);
    }

    #[test]
    fn oversized_payload_is_truncated() {
        let mut t = tx(1, 1, 0);
        let mut out = Vec::new();
        t.push(&vec![0u8; MAX_PAYLOAD_SIZE + 10], &mut out);
        assert_eq!(t.stats().packets_truncated, 1);
        let data = out.last().unwrap();
        assert_eq!(
            data.mpdu.len(),
            crate::wire::WIFI_MTU,
            "a full payload fills the radio MTU"
        );
    }
}
