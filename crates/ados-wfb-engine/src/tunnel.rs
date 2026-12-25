//! IP tunnel over a pair of planes (one transmitting, one receiving).
//!
//! Framing: each IP packet becomes a record `size:u16 (big-endian) | packet`.
//! Records are batched into one payload of at most [`TUNNEL_MTU`] bytes; a
//! batch is sent when the next record would not fit or [`AGG_TIMEOUT`] after
//! its first record. An empty payload is a keepalive: every
//! [`KEEPALIVE_INTERVAL`] one is sent when nothing arrived from the peer for
//! two intervals, or nothing was sent to it for one. Received keepalives are
//! dropped; received batches are split back into packets.

use std::time::{Duration, Instant};

use crate::keys::KeyPair;
use crate::rx::{RxConfig, RxMeta, WfbRx};
use crate::stats::{RxStats, TxStats};
use crate::tx::{OutFrame, TxConfig, TxError, WfbTx};

/// Largest batch payload.
pub const TUNNEL_MTU: usize = 1445;
/// Largest IP packet: the MTU of the tunnel interface.
pub const TUN_MTU: usize = TUNNEL_MTU - RECORD_HEADER_LEN;
/// Longest a record waits for company before its batch is sent.
pub const AGG_TIMEOUT: Duration = Duration::from_millis(5);
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(500);

const RECORD_HEADER_LEN: usize = 2;

/// Tunnel framing counters (cumulative).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TunnelStats {
    /// IP packets accepted for sending.
    pub packets_in: u64,
    /// IP packets refused for exceeding [`TUN_MTU`].
    pub packets_oversize: u64,
    pub batches_out: u64,
    pub keepalives_out: u64,
    /// IP packets recovered from received batches.
    pub packets_out: u64,
    pub keepalives_in: u64,
    /// Received batches whose records ran past the end.
    pub batches_truncated: u64,
}

pub struct Tunnel {
    tx: WfbTx,
    rx: WfbRx,
    batch: Vec<u8>,
    batch_deadline: Option<Instant>,
    next_keepalive: Option<Instant>,
    /// Keepalive intervals left before the peer counts as silent.
    rx_grace: u8,
    /// Keepalive intervals left before we count as silent.
    tx_grace: u8,
    decoded: Vec<Vec<u8>>,
    stats: TunnelStats,
}

impl Tunnel {
    pub fn new(tx: TxConfig, rx: RxConfig, kp: &KeyPair) -> Result<Self, TxError> {
        Ok(Self::from_parts(WfbTx::new(tx, kp)?, WfbRx::new(rx, kp)))
    }

    pub(crate) fn from_parts(tx: WfbTx, rx: WfbRx) -> Self {
        Self {
            tx,
            rx,
            batch: Vec::with_capacity(TUNNEL_MTU),
            batch_deadline: None,
            next_keepalive: None,
            rx_grace: 0,
            tx_grace: 0,
            decoded: Vec::new(),
            stats: TunnelStats::default(),
        }
    }

    /// Queues one IP packet read from the tunnel interface.
    pub fn send(&mut self, now: Instant, packet: &[u8], out: &mut Vec<OutFrame>) {
        self.tx_grace = 1;
        if packet.len() > TUN_MTU {
            self.stats.packets_oversize += 1;
            return;
        }
        self.stats.packets_in += 1;
        if self.batch.len() + RECORD_HEADER_LEN + packet.len() > TUNNEL_MTU {
            self.flush(out);
        }
        // Bounded by TUN_MTU above.
        self.batch
            .extend_from_slice(&(packet.len() as u16).to_be_bytes());
        self.batch.extend_from_slice(packet);
        if self.batch_deadline.is_none() {
            self.batch_deadline = Some(now + AGG_TIMEOUT);
        }
    }

    /// Batch timeout, keepalives and the transmitter's own periodic work.
    /// Call at least every [`AGG_TIMEOUT`].
    pub fn tick(&mut self, now: Instant, out: &mut Vec<OutFrame>) {
        if self.batch_deadline.is_some_and(|d| now >= d) {
            self.flush(out);
        }
        match self.next_keepalive {
            None => self.next_keepalive = Some(now + KEEPALIVE_INTERVAL),
            Some(due) if now >= due => {
                if self.rx_grace == 0 || self.tx_grace == 0 {
                    self.tx.push(&[], out);
                    self.stats.keepalives_out += 1;
                }
                self.rx_grace = self.rx_grace.saturating_sub(1);
                self.tx_grace = self.tx_grace.saturating_sub(1);
                let mut next = due + KEEPALIVE_INTERVAL;
                while next <= now {
                    next += KEEPALIVE_INTERVAL;
                }
                self.next_keepalive = Some(next);
            }
            Some(_) => {}
        }
        self.tx.tick(now, out);
    }

    /// The highest session epoch accepted from the peer.
    pub fn rx_epoch(&self) -> u64 {
        self.rx.epoch()
    }

    /// Handles one received MPDU; recovered IP packets go to `out`.
    pub fn on_frame(&mut self, mpdu: &[u8], meta: &RxMeta, out: &mut Vec<Vec<u8>>) {
        let mut decoded = std::mem::take(&mut self.decoded);
        self.rx.on_frame(mpdu, meta, &mut decoded);
        for msg in decoded.drain(..) {
            self.unbatch(&msg, out);
        }
        self.decoded = decoded;
    }

    /// Handles one forwarded wfb packet (802.11 header already stripped).
    pub fn on_forwarded(&mut self, raw_fragment: &[u8], meta: &RxMeta, out: &mut Vec<Vec<u8>>) {
        let mut decoded = std::mem::take(&mut self.decoded);
        self.rx.on_forwarded(raw_fragment, meta, &mut decoded);
        for msg in decoded.drain(..) {
            self.unbatch(&msg, out);
        }
        self.decoded = decoded;
    }

    /// The transmitting plane, for rate and FEC changes.
    pub fn tx_mut(&mut self) -> &mut WfbTx {
        &mut self.tx
    }

    pub fn tx_stats(&self) -> TxStats {
        self.tx.stats()
    }

    pub fn rx_stats(&self) -> RxStats {
        self.rx.stats()
    }

    pub fn stats(&self) -> TunnelStats {
        self.stats.clone()
    }

    fn flush(&mut self, out: &mut Vec<OutFrame>) {
        self.batch_deadline = None;
        if self.batch.is_empty() {
            return;
        }
        self.tx.push(&self.batch, out);
        self.batch.clear();
        self.stats.batches_out += 1;
    }

    fn unbatch(&mut self, msg: &[u8], out: &mut Vec<Vec<u8>>) {
        self.rx_grace = 2;
        if msg.is_empty() {
            self.stats.keepalives_in += 1;
            return;
        }
        let mut rest = msg;
        while !rest.is_empty() {
            let Some((size, body)) = rest
                .split_first_chunk::<RECORD_HEADER_LEN>()
                .map(|(h, body)| (usize::from(u16::from_be_bytes(*h)), body))
                .filter(|(size, body)| *size <= body.len())
            else {
                self.stats.batches_truncated += 1;
                return;
            };
            out.push(body[..size].to_vec());
            self.stats.packets_out += 1;
            rest = &body[size..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KeyRng;
    use crate::frame::FrameType;
    use crate::keys::LinkKeys;
    use crate::tx::tests::rate;

    fn pair() -> (Tunnel, Tunnel) {
        let keys = LinkKeys::from_seeds(&[1; 32], &[2; 32]);
        let cfg = |port| TxConfig {
            link_id: 0x00a0_b0c0,
            radio_port: port,
            fec_k: 1,
            fec_n: 2,
            fec_timeout_ms: 0,
            frame_type: FrameType::Data,
            rate: rate(),
            epoch: 0,
        };
        let rx = |port| RxConfig {
            link_id: 0x00a0_b0c0,
            radio_port: port,
            epoch_floor: 0,
        };
        let drone = Tunnel::from_parts(
            WfbTx::with_rng(cfg(0x7f), &keys.drone, KeyRng::from_seed([5; 32])).unwrap(),
            WfbRx::new(rx(0xff), &keys.drone),
        );
        let gs = Tunnel::from_parts(
            WfbTx::with_rng(cfg(0xff), &keys.gs, KeyRng::from_seed([6; 32])).unwrap(),
            WfbRx::new(rx(0x7f), &keys.gs),
        );
        (drone, gs)
    }

    fn deliver(frames: &[OutFrame], to: &mut Tunnel) -> Vec<Vec<u8>> {
        let mut ip = Vec::new();
        for f in frames {
            to.on_frame(&f.mpdu, &RxMeta::default(), &mut ip);
        }
        ip
    }

    #[test]
    fn packets_batch_until_timeout_then_cross() {
        let (mut drone, mut gs) = pair();
        let t0 = Instant::now();
        let mut frames = Vec::new();
        drone.send(t0, &[0x45; 100], &mut frames);
        drone.send(t0, &[0x46; 200], &mut frames);
        assert!(frames.is_empty(), "records wait for the batch timeout");
        drone.tick(t0 + AGG_TIMEOUT, &mut frames);
        let ip = deliver(&frames, &mut gs);
        assert_eq!(ip, vec![vec![0x45; 100], vec![0x46; 200]]);
        assert_eq!(drone.stats().batches_out, 1);
        // The parity copy of the batch is a duplicate and delivers nothing new.
        assert_eq!(gs.stats().packets_out, 2);
    }

    #[test]
    fn full_batch_is_sent_before_the_record_that_does_not_fit() {
        let (mut drone, mut gs) = pair();
        let t0 = Instant::now();
        let mut frames = Vec::new();
        drone.send(t0, &[1; 1000], &mut frames);
        drone.send(t0, &[2; 1000], &mut frames);
        assert_eq!(drone.stats().batches_out, 1);
        drone.send(t0, &[3; TUN_MTU + 1], &mut frames);
        assert_eq!(drone.stats().packets_oversize, 1);
        drone.tick(t0 + AGG_TIMEOUT, &mut frames);
        let ip = deliver(&frames, &mut gs);
        assert_eq!(ip, vec![vec![1; 1000], vec![2; 1000]]);
    }

    #[test]
    fn keepalive_sent_when_peer_is_silent_and_dropped_on_receipt() {
        let (mut drone, mut gs) = pair();
        let t0 = Instant::now();
        let mut frames = Vec::new();
        drone.tick(t0, &mut frames);
        drone.tick(t0 + KEEPALIVE_INTERVAL, &mut frames);
        assert_eq!(drone.stats().keepalives_out, 1);
        let ip = deliver(&frames, &mut gs);
        assert!(ip.is_empty());
        assert_eq!(gs.stats().keepalives_in, 1);
    }

    #[test]
    fn truncated_batch_keeps_complete_records() {
        let (_, mut gs) = pair();
        let mut ip = Vec::new();
        gs.unbatch(&[0, 2, 0xaa, 0xbb, 0, 9, 0xcc], &mut ip);
        assert_eq!(ip, vec![vec![0xaa, 0xbb]]);
        assert_eq!(gs.stats().batches_truncated, 1);
    }
}
