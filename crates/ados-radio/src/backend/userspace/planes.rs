//! The drone's data planes run in-process on the link engine and move frames
//! through the radio driver daemon, on the same local UDP ports the kernel
//! path uses, so everything above the radio is unchanged.
//!
//! Transmit planes read UDP datagrams, run them through a [`WfbTx`] and hand
//! the frames to the daemon. Receive planes take the daemon's frames, run
//! them through a [`WfbRx`] and re-emit the payloads over UDP.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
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

/// How often transmit planes run their timers (FEC block close, session
/// re-announce).
const TICK: Duration = Duration::from_millis(20);

/// One transmit plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxPlane {
    pub name: &'static str,
    pub radio_port: u8,
    pub link_id: u32,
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
    pub frame_bytes: AtomicU64,
}

struct TxSide {
    plane: TxPlane,
    local: std::net::SocketAddr,
    wfb: Mutex<WfbTx>,
    counters: TxCounters,
}

struct RxSide {
    plane: RxPlane,
    wfb: std::sync::Mutex<WfbRx>,
    last_valid: std::sync::Mutex<Option<Instant>>,
}

/// Running planes of one adapter.
pub struct UserspacePlanes {
    adapter: u32,
    client: Arc<RadiodClient>,
    tx: Vec<Arc<TxSide>>,
    rx: Vec<Arc<RxSide>>,
    tasks: Vec<JoinHandle<()>>,
    rate: std::sync::Mutex<RateSel>,
}

impl UserspacePlanes {
    /// Start every plane. `rx_frames` is the daemon's receive stream for
    /// `adapter`. UDP ports bind on 127.0.0.1.
    pub async fn start(
        client: Arc<RadiodClient>,
        mut rx_frames: mpsc::Receiver<RxMsg>,
        adapter: u32,
        key: &KeyPair,
        rate: RateSel,
        tx_planes: &[TxPlane],
        rx_planes: &[RxPlane],
    ) -> Result<Self, PlaneError> {
        let mut tx = Vec::new();
        let mut tasks = Vec::new();
        for p in tx_planes {
            let cfg = TxConfig {
                link_id: p.link_id,
                radio_port: p.radio_port,
                fec_k: p.fec_k,
                fec_n: p.fec_n,
                fec_timeout_ms: p.fec_timeout_ms,
                frame_type: FrameType::Data,
                rate,
            };
            let sock = UdpSocket::bind(("127.0.0.1", p.udp_in)).await?;
            let side = Arc::new(TxSide {
                plane: *p,
                local: sock.local_addr()?,
                wfb: Mutex::new(WfbTx::new(cfg, key)?),
                counters: TxCounters::default(),
            });
            tasks.push(tokio::spawn(udp_to_air(
                sock,
                Arc::clone(&side),
                Arc::clone(&client),
                adapter,
            )));
            tx.push(side);
        }
        tasks.push(tokio::spawn(tick_loop(
            tx.clone(),
            Arc::clone(&client),
            adapter,
        )));
        let mut rx = Vec::new();
        let mut outs = Vec::new();
        for p in rx_planes {
            let cfg = RxConfig {
                link_id: p.link_id,
                radio_port: p.radio_port,
            };
            rx.push(Arc::new(RxSide {
                plane: *p,
                wfb: std::sync::Mutex::new(WfbRx::new(cfg, key)),
                last_valid: std::sync::Mutex::new(None),
            }));
            let s = UdpSocket::bind("127.0.0.1:0").await?;
            s.connect(("127.0.0.1", p.udp_out)).await?;
            outs.push(s);
        }
        let rx_sides = rx.clone();
        tasks.push(tokio::spawn(async move {
            let mut payloads = Vec::new();
            while let Some(m) = rx_frames.recv().await {
                if m.id != adapter || m.flags & ados_radio_wire::RX_FLAG_CRC_OK == 0 {
                    continue;
                }
                let meta = RxMeta {
                    rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
                    snr_db: chains(&m.snr_db, 0),
                    adapter: m.id,
                    tsf_us: m.tsf_us,
                };
                for (side, out) in rx_sides.iter().zip(&outs) {
                    {
                        let mut wfb = side.wfb.lock().unwrap_or_else(|e| e.into_inner());
                        wfb.on_frame(&m.mpdu, &meta, &mut payloads);
                    }
                    if !payloads.is_empty() {
                        *side.last_valid.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Instant::now());
                    }
                    for p in payloads.drain(..) {
                        // A consumer that is not listening yet refuses the
                        // datagram; keep decoding.
                        let _ = out.send(&p).await;
                    }
                }
            }
        }));
        Ok(Self {
            adapter,
            client,
            tx,
            rx,
            tasks,
            rate: std::sync::Mutex::new(rate),
        })
    }

    pub fn adapter(&self) -> u32 {
        self.adapter
    }

    /// Change the FEC ratio of the plane on `radio_port`.
    pub async fn set_fec(&self, radio_port: u8, k: u8, n: u8) -> Result<(), PlaneError> {
        let side = self.tx_side(radio_port)?;
        side.wfb.lock().await.set_fec(k, n)?;
        Ok(())
    }

    /// Change the modulation of every transmit plane.
    pub async fn set_rate(&self, rate: RateSel) {
        *self.rate.lock().unwrap_or_else(|e| e.into_inner()) = rate;
        for side in &self.tx {
            side.wfb.lock().await.set_rate(rate);
        }
    }

    pub fn rate(&self) -> RateSel {
        *self.rate.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn tx_stats(&self, radio_port: u8) -> Result<TxStats, PlaneError> {
        Ok(self.tx_side(radio_port)?.wfb.lock().await.stats())
    }

    pub fn tx_counters(&self, radio_port: u8) -> Option<&TxCounters> {
        self.tx
            .iter()
            .find(|s| s.plane.radio_port == radio_port)
            .map(|s| &s.counters)
    }

    pub fn rx_stats(&self, radio_port: u8) -> Option<RxStats> {
        self.rx
            .iter()
            .find(|s| s.plane.radio_port == radio_port)
            .map(|s| s.wfb.lock().unwrap_or_else(|e| e.into_inner()).stats())
    }

    /// Last time any receive plane produced a payload.
    pub fn last_valid_rx(&self) -> Option<Instant> {
        self.rx
            .iter()
            .filter_map(|s| *s.last_valid.lock().unwrap_or_else(|e| e.into_inner()))
            .max()
    }

    /// `(queued, dropped locally, refused by the daemon)` frame counts.
    pub fn tx_frame_counts(&self) -> (u64, u64, u64) {
        self.client.tx_counts()
    }

    /// Address the transmit plane on `radio_port` listens on (port 0 in a
    /// [`TxPlane`] binds an ephemeral port).
    pub fn tx_addr(&self, radio_port: u8) -> Option<std::net::SocketAddr> {
        self.tx
            .iter()
            .find(|s| s.plane.radio_port == radio_port)
            .map(|s| s.local)
    }

    fn tx_side(&self, radio_port: u8) -> Result<&Arc<TxSide>, PlaneError> {
        self.tx
            .iter()
            .find(|s| s.plane.radio_port == radio_port)
            .ok_or(PlaneError::NoSuchPlane(radio_port))
    }
}

impl Drop for UserspacePlanes {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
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
        side.counters
            .frame_bytes
            .fetch_add(f.mpdu.len() as u64, Ordering::Relaxed);
        client.send_tx(tx_msg(adapter, f));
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

async fn tick_loop(sides: Vec<Arc<TxSide>>, client: Arc<RadiodClient>, adapter: u32) {
    let mut iv = tokio::time::interval(TICK);
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut frames = Vec::new();
    loop {
        iv.tick().await;
        let now = Instant::now();
        for side in &sides {
            side.wfb.lock().await.tick(now, &mut frames);
            send_frames(side, &client, adapter, &mut frames);
        }
    }
}
