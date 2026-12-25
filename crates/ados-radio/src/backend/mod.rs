//! The radio backend seam: the lowest layer of the radio service, which turns
//! an adapter into the loopback UDP planes (video in on 5600, control out on
//! 5803, control back on 5810, the aux pair). Everything above it consumes the
//! planes and the counters [`RadioBackend::plane_stats`] reports.
//!
//! One backend exists: [`KernelMonitorBackend`], Linux monitor mode through
//! `iw` with the wfb-ng binaries running as process groups. [`select`] maps
//! `video.wfb.backend` onto it.
//!
//! The verbs are async because the radio service is a tokio service and every
//! kernel step is a bounded subprocess. They take `&self` and keep the live
//! radio inside the backend: the service loop, the hop supervisor and the
//! in-place PHY recovery drive one backend concurrently, exactly as they drove
//! the interface and the process group before, and a `&mut self` retune would
//! put a lock in front of a channel set that never waited on one.

pub mod kernel;
pub mod select;
#[cfg(feature = "userspace-usb")]
pub mod userspace;

use std::sync::Arc;
use std::time::Instant;

use ados_protocol::logd::emitter::EventEmitter;

use crate::adapter::{DetectedAdapter, RegError};
use crate::cmdsock::TxPowerState;
use crate::reg_gate::Posture;
use ados_link_model::config::WfbConfig;
use ados_link_model::link_quality::LinkStats;

pub use kernel::{probe_kernel_monitor, KernelMonitorBackend};
pub use select::{log_resolved, log_selection, resolve, select_backend, Selection};

/// The backend the drone radio service runs, chosen at start.
pub type DynBackend = Arc<dyn RadioBackend<Planes = LivePlanes>>;

/// Which backend drives the link. Logged at selection; the wire string is the
/// `backend` value the stats sidecars carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// Linux monitor mode plus the wfb-ng binaries.
    KernelMonitor,
    /// A userspace USB driver plus the in-process engine.
    UserspaceUsb,
}

impl BackendKind {
    /// The wire string: `kernel` or `userspace`.
    pub fn as_wire(self) -> &'static str {
        match self {
            BackendKind::KernelMonitor => "kernel",
            BackendKind::UserspaceUsb => "userspace",
        }
    }
}

/// What a non-destructive probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendAvailability {
    /// This backend can drive an adapter on this host.
    Ready,
    /// The host could run this backend but a precondition is missing (named).
    Unavailable(&'static str),
    /// This backend cannot run on this host at all (named).
    Impossible(&'static str),
}

/// What a bring-up hands the service, whatever the backend.
pub struct LivePlanes {
    /// The running planes. The operator command socket, the bitrate
    /// controller, the aux stream and the counter watchdogs work through it.
    pub processes: crate::process::PlaneHandle,
    /// The TX power the bring-up applied and measured.
    pub tx_dbm: i8,
}

/// Backend-agnostic plane counters. `None` means this end does not measure the
/// value (a drone runs no video receiver; a receiver injects no video), never
/// zero standing in for an unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaneStats {
    /// Bytes the video plane injected onto the radio, cumulative.
    pub data_tx_bytes: Option<u64>,
    /// Bytes the video plane decoded, cumulative.
    pub data_rx_bytes: Option<u64>,
    /// Packets the video plane decoded (passed FEC and decrypt), cumulative.
    pub data_rx_packets: Option<u64>,
    /// Control-plane frames decoded, cumulative.
    pub ctrl_rx_packets: Option<u64>,
    /// Fragments the FEC decoder recovered, cumulative.
    pub fec_recovered: Option<u64>,
    /// When the last decoded interval with traffic arrived.
    pub last_valid_rx: Option<Instant>,
    /// The adapter's enumerated USB link speed.
    pub adapter_usb_mbps: Option<u32>,
}

/// Why a backend verb did not complete.
#[derive(Debug)]
pub enum RadioError {
    /// No radio is up: `bring_up` has not succeeded, or `shut_down` ran.
    NotUp,
    /// The radio did not land on `channel` (verified by readback).
    ChannelNotLanded { channel: u8 },
    /// No in-budget TX power took, or the PHY stayed at the muted floor, on
    /// `channel`.
    NotRadiating { channel: u8 },
    /// The regulatory gate refused the bring-up.
    Regulatory(RegError),
    /// The data and control planes could not be started.
    PlanesNotStarted(std::io::Error),
    /// The planes did not come back after a restart.
    PlanesNotRestarted,
}

impl RadioError {
    /// A short, stable token for sidecars and structured logs. A regulatory
    /// refusal carries the gate's own token.
    pub fn reason_code(&self) -> &'static str {
        match self {
            RadioError::NotUp => "not_up",
            RadioError::ChannelNotLanded { .. } => "channel_not_landed",
            RadioError::NotRadiating { .. } => "not_radiating",
            RadioError::Regulatory(e) => e.reason_code(),
            RadioError::PlanesNotStarted(_) => "planes_not_started",
            RadioError::PlanesNotRestarted => "planes_not_restarted",
        }
    }
}

impl std::fmt::Display for RadioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RadioError::NotUp => write!(f, "radio is not up"),
            RadioError::ChannelNotLanded { channel } => {
                write!(f, "radio did not land on channel {channel}")
            }
            RadioError::NotRadiating { channel } => {
                write!(f, "radio is not radiating on channel {channel}")
            }
            RadioError::Regulatory(e) => write!(f, "regulatory gate refused: {e}"),
            RadioError::PlanesNotStarted(e) => write!(f, "planes did not start: {e}"),
            RadioError::PlanesNotRestarted => write!(f, "planes did not restart"),
        }
    }
}

impl std::error::Error for RadioError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RadioError::Regulatory(e) => Some(e),
            RadioError::PlanesNotStarted(e) => Some(e),
            _ => None,
        }
    }
}

/// One bring-up: what the service resolved before the radio is touched.
pub struct BringUp<'a> {
    /// The config the planes start from: the boot config, or the data-plane
    /// trio the previous group ran over it.
    pub cfg: &'a WfbConfig,
    /// The adapter the role resolver selected.
    pub adapter: &'a DetectedAdapter,
    /// The channel to land on.
    pub channel: u8,
    /// The rendezvous home the regulatory re-assert is judged against.
    pub rendezvous: u8,
    /// Whether the wanted domain permits `rendezvous` (the channel gate's
    /// verdict for this adapter).
    pub rendezvous_permitted: bool,
    /// The operating-region posture.
    pub region: &'a Posture,
    /// The requested and applied TX power. The bring-up records what it
    /// applied here.
    pub tx_power: &'a TxPowerState,
    /// Sizes the video queue in front of the data-plane transmitter.
    pub video_queue: &'a crate::video_queue::VideoQueue,
    /// The uplink link block the planes' receivers feed.
    pub link: Arc<tokio::sync::Mutex<LinkStats>>,
    /// Where discrete verdicts (the regulatory re-assert) are shipped.
    pub events: &'a EventEmitter,
}

/// The radio backend: silicon to localhost UDP planes.
#[async_trait::async_trait]
pub trait RadioBackend: Send + Sync {
    /// What a successful bring-up hands the service: the live planes.
    type Planes: Send;

    /// Which backend this is.
    fn kind(&self) -> BackendKind;

    /// Whether this backend can drive an adapter on this host. Mutates nothing:
    /// no mode change, no device claim, no touch of the management link.
    fn probe(cfg: &WfbConfig) -> BackendAvailability
    where
        Self: Sized;

    /// Land the adapter on the channel, radiating at an in-budget power, and
    /// start the data and control planes. After `Ok` the planes exist; whether
    /// bytes flow is what [`Self::plane_stats`] reports.
    async fn bring_up(&self, req: BringUp<'_>) -> Result<Self::Planes, RadioError>;

    /// Move the live radio to `channel` without a teardown, verified.
    async fn retune(&self, channel: u8, region: &Posture) -> Result<(), RadioError>;

    /// Re-establish radiation on `channel` in place after a runtime PHY mute,
    /// without stopping the planes. Returns the applied power, also recorded
    /// on `tx_power`.
    async fn restore_radiating(
        &self,
        channel: u8,
        region: &Posture,
        tx_power: &TxPowerState,
    ) -> Result<i8, RadioError>;

    /// Restart every plane on the channel the radio is on now, keeping the
    /// live data-plane tunables.
    async fn restart_planes(&self) -> Result<(), RadioError>;

    /// Stop the planes and keep the adapter, ahead of the next bring-up.
    async fn stop_planes(&self) -> Result<(), RadioError>;

    /// The live plane counters.
    async fn plane_stats(&self) -> PlaneStats;

    /// Stop the planes and release the adapter. Idempotent.
    async fn shut_down(&self) -> Result<(), RadioError>;

    /// Find the adapter this backend would drive, with the channel sets the
    /// regulatory gates judge for it. Touches no radio state.
    async fn detect(&self, cfg: &WfbConfig) -> Detection;

    /// Live radio facts, read each heartbeat. Fields are `None` where the
    /// backend did not read them (or no radio is up).
    async fn read_info(&self) -> RadioInfo;

    /// Channels ranked for a hop target as `(channel, busy score)`, lower is
    /// quieter; every standard channel at 0 when no survey ran.
    async fn scan_channels(&self) -> Vec<(u8, u32)>;

    /// After a scan, put the adapter back in the receive mode the planes need
    /// on `channel`.
    async fn restore_after_scan(&self, channel: u8);

    /// This radio's capabilities for the RadioCaps it advertises; `None` on a
    /// backend that does not advertise (the kernel path) or with no radio up.
    async fn local_caps(&self) -> Option<ados_link_model::hop::caps::LocalCaps>;

    /// Run the data plane at `phy` toward the peer: the live channel at the
    /// width where it has one, LDPC and STBC per packet. Later retunes keep it.
    /// Returns whether it was applied.
    async fn apply_link_phy(&self, phy: ados_link_model::hop::caps::LinkPhy) -> bool;
}

/// What adapter detection found.
#[derive(Debug, Clone, Default)]
pub struct Detection {
    /// Every adapter seen, for the adapters sidecar.
    pub scanned: Vec<crate::adapter::WifiAdapterInfo>,
    /// How many of those were compatible (injection-capable chipset).
    pub compatible: usize,
    /// The adapter to drive, if one was proven.
    pub selected: Option<Selected>,
}

/// The adapter detection selected, with the channel sets the gates judge for
/// it: every channel the regulatory picture enables, and those needing DFS
/// clearance. Empty sets mean "could not determine".
#[derive(Debug, Clone)]
pub struct Selected {
    pub adapter: DetectedAdapter,
    pub enabled: std::collections::BTreeSet<u8>,
    pub dfs: std::collections::BTreeSet<u8>,
}

/// Live radio facts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RadioInfo {
    /// The channel the radio reports being on.
    pub channel: Option<u8>,
    /// The measured TX power.
    pub txpower_dbm: Option<f32>,
    /// The radio driver daemon's version (userspace backend).
    pub daemon_version: Option<String>,
    /// Duration of the last channel change in microseconds, as the radio
    /// measured it (userspace backend).
    pub hop_us_last: Option<u32>,
    /// The data plane's live channel width, MHz (userspace backend).
    pub data_width_mhz: Option<u8>,
}
