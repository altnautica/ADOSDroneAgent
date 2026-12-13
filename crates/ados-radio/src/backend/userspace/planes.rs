//! The drone's data planes run in-process on the link engine and move frames
//! through the radio driver daemon, on the same local UDP ports the kernel
//! path uses, so everything above the radio is unchanged.
//!
//! Transmit planes read UDP datagrams, run them through a [`WfbTx`] and hand
//! the frames to the daemon. Receive planes take the daemon's frames, run
//! them through a [`WfbRx`] and re-emit the payloads over UDP. Planes can be
//! added and removed while running (the aux pair opens on demand).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use ados_radio_wire::{RateKind, RxMsg, TxMsg, TX_FLAG_LDPC, TX_FLAG_SGI, TX_FLAG_STBC};
use ados_wfb_engine::{
    FrameType, KeyPair, OutFrame, RateSel, RxConfig, RxMeta, RxStats, TxConfig, TxError, TxStats,
    WfbRx, WfbTx,
};
use bytes::Bytes;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use super::client::RadiodClient;
use crate::process::TxPlaneCounters;
use crate::tx_liveness::TxPkt;

/// How often transmit planes run their timers (FEC block close, session
/// re-announce).
const TICK: Duration = Duration::from_millis(20);

/// One transmit plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxPlane {
    pub name: &'static str,
    pub radio_port: u8,
    pub link_id: u32,
    /// 0 binds an ephemeral port.
    pub udp_in: u16,
    pub fec_k: u8,
    pub fec_n: u8,
    pub fec_timeout_ms: u32,
}

/// One receive plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxPlane {
    pub name: &'static str,
    pub radio_port: u8,
    pub link_id: u32,
    pub udp_out: u16,
}

/// Cumulative per-plane transmit counters, readable without locking.
#[derive(Debug, Default)]
pub struct TxCounters {
    pub datagrams: AtomicU64,
    pub bytes_in: AtomicU64,
    pub frames: AtomicU64,
    /// Bytes of frames the daemon connection accepted.
    pub frame_bytes: AtomicU64,
    /// Frames dropped because the connection's queue was full.
    pub frames_dropped: AtomicU64,
}

struct TxSide {
    plane: TxPlane,
    local: std::net::SocketAddr,
    wfb: Mutex<WfbTx>,
    counters: TxCounters,
    /// Per-second reports in the shape the transmit watchdogs read.
    stats: Arc<TxPlaneCounters>,
    /// Counter values at the last report.
    reported: std::sync::Mutex<(u64, u64, u64)>,
    ingest: std::sync::Mutex<Option<JoinHandle<()>>>,
}

struct RxSide {
    plane: RxPlane,
    wfb: std::sync::Mutex<WfbRx>,
    last_valid: std::sync::Mutex<Option<Instant>>,
    /// Non-blocking std socket: a send never waits, and needs no runtime
    /// readiness poll before the first datagram.
    out: std::net::UdpSocket,
}

type TxList = Arc<RwLock<Vec<Arc<TxSide>>>>;
type RxList = Arc<RwLock<Vec<Arc<RxSide>>>>;

fn read<T>(l: &RwLock<Vec<Arc<T>>>) -> Vec<Arc<T>> {
    l.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Running planes of one adapter.
pub struct UserspacePlanes {
    adapter: u32,
    client: Arc<RadiodClient>,
    key: KeyPair,
    tx: TxList,
    rx: RxList,
    tasks: Vec<JoinHandle<()>>,
    rate: std::sync::Mutex<RateSel>,
    /// Per-second report passes so far (the planes' own heartbeat, as a
    /// receiver's stats lines are for the process planes).
    reports: Arc<AtomicU64>,
}

impl UserspacePlanes {
    /// Start the planes. `rx_frames` is the daemon's receive stream for
    /// `adapter`. UDP ports bind on 127.0.0.1.
    pub async fn start(
        client: Arc<RadiodClient>,
        rx_frames: mpsc::Receiver<RxMsg>,
        adapter: u32,
        key: &KeyPair,
        rate: RateSel,
        tx_planes: &[TxPlane],
        rx_planes: &[RxPlane],
    ) -> Result<Self, PlaneError> {
        let tx: TxList = Arc::default();
        let rx: RxList = Arc::default();
        let reports = Arc::new(AtomicU64::new(0));
        let tasks = vec![
            tokio::spawn(tick_loop(Arc::clone(&tx), Arc::clone(&client), adapter)),
            tokio::spawn(report_loop(Arc::clone(&tx), Arc::clone(&reports))),
            tokio::spawn(rx_loop(rx_frames, Arc::clone(&rx), adapter)),
        ];
        let planes = Self {
            adapter,
            client,
            key: key.clone(),
            tx,
            rx,
            tasks,
            rate: std::sync::Mutex::new(rate),
            reports,
        };
        for p in tx_planes {
            planes.add_tx(*p).await?;
        }
        for p in rx_planes {
            planes.add_rx(*p).await?;
        }
        Ok(planes)
    }

    pub fn adapter(&self) -> u32 {
        self.adapter
    }

    /// Per-second report passes so far.
    pub fn reports(&self) -> u64 {
        self.reports.load(Ordering::Relaxed)
    }

    pub fn client(&self) -> &Arc<RadiodClient> {
        &self.client
    }

    /// Start a transmit plane at the current modulation.
    pub async fn add_tx(&self, p: TxPlane) -> Result<(), PlaneError> {
        let cfg = TxConfig {
            link_id: p.link_id,
            radio_port: p.radio_port,
            fec_k: p.fec_k,
            fec_n: p.fec_n,
            fec_timeout_ms: p.fec_timeout_ms,
            frame_type: FrameType::Data,
            rate: self.rate(),
        };
        let sock = UdpSocket::bind(("127.0.0.1", p.udp_in)).await?;
        let side = Arc::new(TxSide {
            plane: p,
            local: sock.local_addr()?,
            wfb: Mutex::new(WfbTx::new(cfg, &self.key)?),
            counters: TxCounters::default(),
            stats: Arc::default(),
            reported: std::sync::Mutex::new((0, 0, 0)),
            ingest: std::sync::Mutex::new(None),
        });
        let task = tokio::spawn(udp_to_air(
            sock,
            Arc::clone(&side),
            Arc::clone(&self.client),
            self.adapter,
        ));
        *side.ingest.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
        self.tx
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(side);
        Ok(())
    }

    /// Start a receive plane.
    pub async fn add_rx(&self, p: RxPlane) -> Result<(), PlaneError> {
        let out = std::net::UdpSocket::bind("127.0.0.1:0")?;
        out.set_nonblocking(true)?;
        out.connect(("127.0.0.1", p.udp_out))?;
        let cfg = RxConfig {
            link_id: p.link_id,
            radio_port: p.radio_port,
        };
        self.rx
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(RxSide {
                plane: p,
                wfb: std::sync::Mutex::new(WfbRx::new(cfg, &self.key)),
                last_valid: std::sync::Mutex::new(None),
                out,
            }));
        Ok(())
    }

    /// Stop every plane on `radio_port`. Returns whether any was running.
    pub fn remove(&self, radio_port: u8) -> bool {
        let mut removed = false;
        self.tx
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|s| {
                let keep = s.plane.radio_port != radio_port;
                if !keep {
                    removed = true;
                    if let Some(t) = s.ingest.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        t.abort();
                    }
                }
                keep
            });
        self.rx
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|s| {
                let keep = s.plane.radio_port != radio_port;
                removed |= !keep;
                keep
            });
        removed
    }

    pub fn has_plane(&self, radio_port: u8) -> bool {
        self.tx_side(radio_port).is_ok() || self.rx_side(radio_port).is_some()
    }

    /// Change the FEC ratio of the plane on `radio_port`.
    pub async fn set_fec(&self, radio_port: u8, k: u8, n: u8) -> Result<(), PlaneError> {
        self.tx_side(radio_port)?.wfb.lock().await.set_fec(k, n)?;
        Ok(())
    }

    /// Change the modulation of every transmit plane.
    pub async fn set_rate(&self, rate: RateSel) {
        *self.rate.lock().unwrap_or_else(|e| e.into_inner()) = rate;
        for side in read(&self.tx) {
            side.wfb.lock().await.set_rate(rate);
        }
    }

    pub fn rate(&self) -> RateSel {
        *self.rate.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn tx_stats(&self, radio_port: u8) -> Result<TxStats, PlaneError> {
        Ok(self.tx_side(radio_port)?.wfb.lock().await.stats())
    }

    /// `(datagrams, bytes in, frames, frame bytes accepted)` of a transmit plane.
    pub fn tx_counts(&self, radio_port: u8) -> Option<(u64, u64, u64, u64)> {
        self.tx_side(radio_port).ok().map(|s| {
            let c = &s.counters;
            (
                c.datagrams.load(Ordering::Relaxed),
                c.bytes_in.load(Ordering::Relaxed),
                c.frames.load(Ordering::Relaxed),
                c.frame_bytes.load(Ordering::Relaxed),
            )
        })
    }

    /// Per-second watchdog counters of the transmit plane on `radio_port`.
    pub fn watchdog_stats(&self, radio_port: u8) -> Option<Arc<TxPlaneCounters>> {
        self.tx_side(radio_port).ok().map(|s| Arc::clone(&s.stats))
    }

    pub fn rx_stats(&self, radio_port: u8) -> Option<RxStats> {
        self.rx_side(radio_port)
            .map(|s| s.wfb.lock().unwrap_or_else(|e| e.into_inner()).stats())
    }

    /// Last time any receive plane produced a payload.
    pub fn last_valid_rx(&self) -> Option<Instant> {
        read(&self.rx)
            .iter()
            .filter_map(|s| *s.last_valid.lock().unwrap_or_else(|e| e.into_inner()))
            .max()
    }

    /// `(queued, dropped locally, refused by the daemon)` frame counts.
    pub fn tx_frame_counts(&self) -> (u64, u64, u64) {
        self.client.tx_counts()
    }

    /// Address the transmit plane on `radio_port` listens on.
    pub fn tx_addr(&self, radio_port: u8) -> Option<std::net::SocketAddr> {
        self.tx_side(radio_port).ok().map(|s| s.local)
    }

    fn tx_side(&self, radio_port: u8) -> Result<Arc<TxSide>, PlaneError> {
        read(&self.tx)
            .into_iter()
            .find(|s| s.plane.radio_port == radio_port)
            .ok_or(PlaneError::NoSuchPlane(radio_port))
    }

    fn rx_side(&self, radio_port: u8) -> Option<Arc<RxSide>> {
        read(&self.rx)
            .into_iter()
            .find(|s| s.plane.radio_port == radio_port)
    }
}

impl Drop for UserspacePlanes {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        for s in read(&self.tx) {
            if let Some(t) = s.ingest.lock().unwrap_or_else(|e| e.into_inner()).take() {
                t.abort();
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlaneError {
    #[error("plane socket: {0}")]
    Io(#[from] std::io::Error),
    #[error("link engine: {0}")]
    Engine(#[from] TxError),
    #[error("no transmit plane on radio port {0}")]
    NoSuchPlane(u8),
}

fn chains(v: &[i8], missing: i8) -> [i8; 2] {
    [
        v.first().copied().unwrap_or(missing),
        v.get(1).copied().unwrap_or(missing),
    ]
}

/// Wire frame for one engine output frame on `adapter`.
pub fn tx_msg(adapter: u32, f: OutFrame) -> TxMsg {
    let r = f.rate;
    let mut flags = 0u16;
    if r.sgi {
        flags |= TX_FLAG_SGI;
    }
    if r.ldpc {
        flags |= TX_FLAG_LDPC;
    }
    if r.stbc {
        flags |= TX_FLAG_STBC;
    }
    TxMsg {
        id: adapter,
        flags,
        rate_kind: if r.vht { RateKind::Vht } else { RateKind::Ht },
        rate: r.mcs,
        nss: 1,
        width_mhz: r.width_mhz,
        power_offset_qdb: 0,
        channel: 0,
        mpdu: Bytes::from(f.mpdu),
    }
}

fn send_frames(side: &TxSide, client: &RadiodClient, adapter: u32, frames: &mut Vec<OutFrame>) {
    for f in frames.drain(..) {
        side.counters.frames.fetch_add(1, Ordering::Relaxed);
        let len = f.mpdu.len() as u64;
        if client.send_tx(tx_msg(adapter, f)) {
            side.counters.frame_bytes.fetch_add(len, Ordering::Relaxed);
        } else {
            side.counters.frames_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

async fn udp_to_air(sock: UdpSocket, side: Arc<TxSide>, client: Arc<RadiodClient>, adapter: u32) {
    let mut buf = vec![0u8; 65_536];
    let mut frames = Vec::new();
    loop {
        let Ok(n) = sock.recv(&mut buf).await else {
            continue;
        };
        side.counters.datagrams.fetch_add(1, Ordering::Relaxed);
        side.counters
            .bytes_in
            .fetch_add(n as u64, Ordering::Relaxed);
        side.wfb.lock().await.push(&buf[..n], &mut frames);
        send_frames(&side, &client, adapter, &mut frames);
    }
}

async fn tick_loop(tx: TxList, client: Arc<RadiodClient>, adapter: u32) {
    let mut iv = tokio::time::interval(TICK);
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut frames = Vec::new();
    loop {
        iv.tick().await;
        let now = Instant::now();
        for side in read(&tx) {
            side.wfb.lock().await.tick(now, &mut frames);
            send_frames(&side, &client, adapter, &mut frames);
        }
    }
}

/// Once a second, fold each plane's interval into its watchdog counters, the
/// way the process planes fold one transmitter stats line.
async fn report_loop(tx: TxList, reports: Arc<AtomicU64>) {
    let mut iv = tokio::time::interval(Duration::from_secs(1));
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        iv.tick().await;
        reports.fetch_add(1, Ordering::Relaxed);
        for side in read(&tx) {
            let c = &side.counters;
            let now = (
                c.bytes_in.load(Ordering::Relaxed),
                c.frame_bytes.load(Ordering::Relaxed),
                c.frames_dropped.load(Ordering::Relaxed),
            );
            let mut prev = side.reported.lock().unwrap_or_else(|e| e.into_inner());
            side.stats.record(&TxPkt {
                bytes_in: now.0 - prev.0,
                bytes_injected: now.1 - prev.1,
                packets_dropped: now.2 - prev.2,
            });
            *prev = now;
        }
    }
}

async fn rx_loop(mut frames: mpsc::Receiver<RxMsg>, rx: RxList, adapter: u32) {
    let mut payloads = Vec::new();
    while let Some(m) = frames.recv().await {
        if m.id != adapter || m.flags & ados_radio_wire::RX_FLAG_CRC_OK == 0 {
            continue;
        }
        let meta = RxMeta {
            rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
            snr_db: chains(&m.snr_db, 0),
            adapter: m.id,
            tsf_us: m.tsf_us,
        };
        let sides = rx.read().unwrap_or_else(|e| e.into_inner());
        for side in sides.iter() {
            side.wfb.lock().unwrap_or_else(|e| e.into_inner()).on_frame(
                &m.mpdu,
                &meta,
                &mut payloads,
            );
            if !payloads.is_empty() {
                *side.last_valid.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            }
            for p in payloads.drain(..) {
                // A consumer that is not listening, or a full socket buffer,
                // drops the datagram; decoding goes on.
                let _ = side.out.send(&p);
            }
        }
    }
}
