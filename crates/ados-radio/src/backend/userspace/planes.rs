//! The drone's data planes run in-process on the link engine and move frames
//! through the radio driver daemon, on the same local UDP ports the kernel
//! path uses, so everything above the radio is unchanged.
//!
//! Transmit planes read UDP datagrams, run them through a [`WfbTx`] and hand
//! the frames to the daemon. Receive planes take the daemon's frames, run
//! them through a [`WfbRx`] and re-emit the payloads over UDP. Planes can be
//! added and removed while running (the aux pair opens on demand).

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use ados_radio_wire::{
    RateKind, RxMsg, StatsMsg, TxMsg, TX_FLAG_LDPC, TX_FLAG_PRIORITY, TX_FLAG_SGI, TX_FLAG_STBC,
};
use ados_wfb_engine::{
    load_keypair, FrameType, KeyError, KeyPair, OutFrame, RateSel, RxConfig, RxMeta, RxStats,
    TxConfig, TxError, TxStats, WfbRx, WfbTx,
};
use bytes::Bytes;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use super::client::RadiodClient;
use super::rxlink::RxLink;
use crate::process::TxPlaneCounters;
use crate::session_epoch::{KeyEpochs, PlaneEpochs};
use crate::tx_liveness::TxPkt;
use ados_link_model::hop::caps::LinkPhy;
use ados_link_model::link_quality::LinkStats;

mod io;
pub(crate) mod on_air;
pub(crate) use io::tx_msg;
use io::{report_loop, rx_loop, tick_loop, udp_to_air};

/// How often transmit planes run their timers (FEC block close, session
/// re-announce).
const TICK: Duration = Duration::from_millis(20);
/// The data plane's radio port.
const DATA_RADIO_PORT: u8 = 0;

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
    /// The MCS the plane starts on. Only the data plane's moves afterwards.
    pub mcs: u8,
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

/// A [`TxCounters`] reading, kept from one per-second report to the next.
#[derive(Debug, Default, Clone, Copy)]
struct Reported {
    datagrams: u64,
    bytes_in: u64,
    frame_bytes: u64,
    frames_dropped: u64,
}

struct TxSide {
    plane: TxPlane,
    local: std::net::SocketAddr,
    wfb: Mutex<WfbTx>,
    counters: TxCounters,
    /// Per-second reports in the shape the transmit watchdogs read.
    stats: Arc<TxPlaneCounters>,
    /// Counter values at the last report.
    reported: std::sync::Mutex<Reported>,
    ingest: std::sync::Mutex<Option<JoinHandle<()>>>,
}

struct RxSide {
    plane: RxPlane,
    wfb: std::sync::Mutex<WfbRx>,
    epochs: PlaneEpochs,
    last_valid: std::sync::Mutex<Option<Instant>>,
    link: std::sync::Mutex<RxLink>,
    /// Non-blocking std socket: a send never waits, and needs no runtime
    /// readiness poll before the first datagram.
    out: std::net::UdpSocket,
}

/// Read side of the receive planes' per-second link blocks, held apart from
/// the planes so a supervisor can fold them without the plane lock.
#[derive(Clone)]
pub struct RxLinks(RxList);

impl RxLinks {
    /// The latest block of the receive plane on `radio_port`, with a sequence
    /// number that advances once per interval. `None` when no such plane runs
    /// or no interval has closed yet.
    pub fn latest(&self, radio_port: u8) -> Option<(u64, LinkStats)> {
        read(&self.0)
            .iter()
            .find(|s| s.plane.radio_port == radio_port)
            .and_then(|s| s.link.lock().unwrap_or_else(|e| e.into_inner()).latest())
    }

    pub fn has_plane(&self, radio_port: u8) -> bool {
        read(&self.0)
            .iter()
            .any(|s| s.plane.radio_port == radio_port)
    }
}

type TxList = Arc<RwLock<Vec<Arc<TxSide>>>>;
type RxList = Arc<RwLock<Vec<Arc<RxSide>>>>;

fn read<T>(l: &RwLock<Vec<Arc<T>>>) -> Vec<Arc<T>> {
    l.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A link's key and the session epochs kept for it.
#[derive(Debug, Clone)]
pub struct LinkKey {
    pub pair: KeyPair,
    pub epochs: KeyEpochs,
}

impl LinkKey {
    pub fn load(path: &std::path::Path) -> Result<Self, KeyError> {
        Ok(Self {
            pair: load_keypair(path)?,
            epochs: KeyEpochs::for_key(path),
        })
    }
}

/// Running planes of one adapter.
pub struct UserspacePlanes {
    adapter: u32,
    client: Arc<RadiodClient>,
    key: LinkKey,
    tx: TxList,
    rx: RxList,
    tasks: Vec<JoinHandle<()>>,
    /// Every knob but the MCS, which each plane sets for itself.
    rate: RateSel,
    /// The data plane's MCS, moved by the bitrate controller. The control and
    /// aux planes keep the one they started on, so they outlast the video as the
    /// link fades.
    data_mcs: AtomicU8,
    /// The data plane's width and coding toward the peer, over `rate`; the
    /// control and aux planes keep `rate` so a peer on either width hears them.
    data_phy: std::sync::Mutex<Option<LinkPhy>>,
    /// Per-second report passes the daemon answered (the planes' own
    /// heartbeat, as a receiver's stats lines are for the process planes).
    reports: Arc<AtomicU64>,
}

impl UserspacePlanes {
    /// Start the planes. `rx_frames` is the daemon's receive stream for
    /// `adapter`. UDP ports bind on 127.0.0.1.
    pub async fn start(
        client: Arc<RadiodClient>,
        rx_frames: mpsc::Receiver<RxMsg>,
        adapter: u32,
        key: &LinkKey,
        rate: RateSel,
        tx_planes: &[TxPlane],
        rx_planes: &[RxPlane],
    ) -> Result<Self, PlaneError> {
        let tx: TxList = Arc::default();
        let rx: RxList = Arc::default();
        let reports = Arc::new(AtomicU64::new(0));
        let radio = on_air::radio_stats(&client, adapter).await;
        let tasks = vec![
            tokio::spawn(tick_loop(Arc::clone(&tx), Arc::clone(&client), adapter)),
            tokio::spawn(report_loop(
                Arc::clone(&tx),
                Arc::clone(&rx),
                Arc::clone(&reports),
                Arc::clone(&client),
                adapter,
                radio,
            )),
            tokio::spawn(rx_loop(rx_frames, Arc::clone(&rx), adapter)),
        ];
        let data_mcs = tx_planes
            .iter()
            .find(|p| p.radio_port == DATA_RADIO_PORT)
            .map_or(rate.mcs, |p| p.mcs);
        let planes = Self {
            adapter,
            client,
            key: key.clone(),
            tx,
            rx,
            tasks,
            rate,
            data_mcs: AtomicU8::new(data_mcs),
            data_phy: std::sync::Mutex::new(None),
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

    /// The receive planes' per-second link blocks.
    pub fn rx_links(&self) -> RxLinks {
        RxLinks(Arc::clone(&self.rx))
    }

    /// Start a transmit plane: the data plane at the current modulation, any
    /// other at its own.
    pub async fn add_tx(&self, p: TxPlane) -> Result<(), PlaneError> {
        let cfg = TxConfig {
            link_id: p.link_id,
            radio_port: p.radio_port,
            fec_k: p.fec_k,
            fec_n: p.fec_n,
            fec_timeout_ms: p.fec_timeout_ms,
            frame_type: FrameType::Data,
            rate: self.plane_rate(&p),
            epoch: self.key.epochs.claim(),
        };
        let sock = UdpSocket::bind(("127.0.0.1", p.udp_in)).await?;
        let side = Arc::new(TxSide {
            plane: p,
            local: sock.local_addr()?,
            wfb: Mutex::new(WfbTx::new(cfg, &self.key.pair)?),
            counters: TxCounters::default(),
            stats: Arc::default(),
            reported: std::sync::Mutex::default(),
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
        let epochs = self.key.epochs.plane(p.link_id, p.radio_port);
        let cfg = RxConfig {
            link_id: p.link_id,
            radio_port: p.radio_port,
            epoch_floor: epochs.floor(),
        };
        self.rx
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(RxSide {
                plane: p,
                wfb: std::sync::Mutex::new(WfbRx::new(cfg, &self.key.pair)),
                epochs,
                last_valid: std::sync::Mutex::new(None),
                link: std::sync::Mutex::new(RxLink::default()),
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

    /// Change the MCS of the data plane (port 0).
    pub async fn set_data_mcs(&self, mcs: u8) {
        self.data_mcs.store(mcs, Ordering::Relaxed);
        self.apply_data_rate().await;
    }

    /// Run the data plane (port 0) at `phy` over the base rate.
    pub async fn set_data_phy(&self, phy: LinkPhy) {
        *self.data_phy.lock().unwrap_or_else(|e| e.into_inner()) = Some(phy);
        self.apply_data_rate().await;
    }

    async fn apply_data_rate(&self) {
        if let Ok(side) = self.tx_side(DATA_RADIO_PORT) {
            let mut wfb = side.wfb.lock().await;
            wfb.set_rate(self.plane_rate(&side.plane));
        }
    }

    /// The data plane's PHY over the base rate, `None` before one was set.
    pub fn data_phy(&self) -> Option<LinkPhy> {
        *self.data_phy.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The rate `plane` transmits at.
    fn plane_rate(&self, plane: &TxPlane) -> RateSel {
        let mut r = self.rate;
        r.mcs = plane.mcs;
        if plane.radio_port == DATA_RADIO_PORT {
            r.mcs = self.data_mcs.load(Ordering::Relaxed);
            if let Some(p) = self.data_phy() {
                r.width_mhz = p.width_mhz;
                r.ldpc = p.ldpc;
                r.stbc = p.stbc;
            }
        }
        r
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
