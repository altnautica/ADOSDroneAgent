//! Flight-controller serial link.
//!
//! Transport scope: serial is the default and the production path on the dev
//! rigs. A configured port starting with `tcp:` or `udp:` opens a TCP or UDP
//! MAVLink transport instead, for SITL bench and demo use.
//!
//! MAVLink-over-ELRS ingest: when the `radio.crsf` block declares the RC
//! module runs its native MAVLink mode, the module is a MAVLink byte carrier
//! (the module firmware owns the CRSF air protocol internally — nothing here
//! parses CRSF) and THIS router ingests the carrier as its FC source: the
//! pinned serial device at the fixed MAVLink-mode baud, or a UDP listen on the
//! conventional port for the WiFi backpack. The resolved source replaces both
//! the configured port and discovery — the RC lane service holds off the
//! device in that mode, so the port has exactly one owner, and a fallback
//! sweep would latch some other port while the module sat unused. In
//! `crsf_rc` mode the ownership inverts: the RC lane service owns the pin and
//! [`FcConnection::candidate_ports`] excludes it.
//!
//! This source's direction is asymmetric by default. The router reads inbound
//! MAVLink (telemetry up, so the drone appears and telemetry flows), but the
//! host->FC command-down direction is GATED CLOSED — [`FcConnection::run`]
//! installs no writer for a MAVLink-over-ELRS source until
//! `radio.crsf.mavlink_command_enabled` is set (see
//! [`FcConnection::command_down_gated`]). With the marker off (the default and
//! only current state) the source is telemetry-only; every other FC source
//! (serial / UDP / TCP / discovery) keeps its full command path.
//!
//! Split by concern: [`framing`] (MAVLink frame extraction), [`transport`]
//! (serial discovery, TCP/UDP open, write/persist helpers), [`send_scheduler`]
//! (FC send paths and the periodic send cadences, with the [`Scheduler`]
//! group), [`link_state`] (the [`LinkIo`] write side and the [`FcIdentity`]
//! of the open link), [`status`] (read-only accessors and the [`Liveness`]
//! evidence), [`reader`] (the connect/read reconnect FSM) and [`ingest`]
//! (the per-read work and the fan-out). This file owns the [`FcConnection`]
//! fields and their construction.

mod client_framer;
mod client_use;
pub(crate) use client_framer::ClientFramer;
#[cfg(any(unix, test))]
pub(crate) use client_framer::ConnFramers;
mod framing;
pub mod imu_fallback;
pub mod injector_gate;
mod link_state;
mod msp_armed;
mod msp_gate;
mod send_scheduler;
pub use send_scheduler::ClientOrigin;
pub(crate) use send_scheduler::FC_MAX_SINGLE_WRITE;
mod stick_latch;
pub use stick_latch::Caller;
pub mod swarm_setpoint;
pub(crate) mod transport;
mod visor_gate;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use ados_protocol::mavlink::ardupilotmega::MavMessage;
use ados_protocol::mavlink::{self, MavHeader};
use ados_protocol::shutdown::Shutdown;
use bytes::Bytes;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{broadcast, Mutex};

use crate::config::{CrsfMavlinkSource, MavlinkConfig, CRSF_MAVLINK_BAUD};
use crate::param_cache::ParamCache;
use crate::rx_frame::RxFrame;
use crate::state::{VehicleSource, VehicleState};

use ados_protocol::hwcaps::is_rc_bridge_usb_id;
use framing::count_msp_frame_starts;
pub(crate) use framing::{extract_client_frames, extract_frames};
use transport::{
    is_candidate_port, now_iso, open_serial, open_udp_listen, parse_net_spec, probe_baud,
    same_device, split_serial, BoxedReadHalf, NetSpec, ParamPersister, ProbeOutcome, UdpAdapter,
    BAUD_CANDIDATES, BAUD_FALLBACK,
};

pub(crate) use link_state::{FcIdentity, LinkIo};
pub(crate) use send_scheduler::Scheduler;
pub(crate) use status::Liveness;

/// Fixed interval between flight-controller reconnect attempts.
///
/// Flat, with no ceiling and no attempt cap. This is the sole
/// command-and-control path to the vehicle and there is no packaged fallback,
/// so a ladder that walked 1→2→4→8→16→30 s left a drone up to half a minute
/// with no FC link and no telemetry after a USB replug or a brownout, and an
/// operator staring at a dead vehicle with no explanation for why reconnection
/// was slow. The 3 s floor is what keeps a persistently unwritable port (one
/// that opens but never accepts a write, so the 1 Hz companion heartbeat fails
/// every time) from pinning the loop in a hot re-open cycle.
pub(crate) const RECONNECT_INTERVAL: Duration = Duration::from_secs(3);

/// A decoded HEARTBEAT older than this means the FC link is open but the
/// autopilot is no longer talking: the transport may still be up (the serial
/// node is open, bytes may even be flowing) but no fresh HEARTBEAT has arrived,
/// so the link is NOT confirmed alive. A port that opens at a fixed baud but
/// never sees a HEARTBEAT (a wrong baud, an unpowered FC, a cable on the wrong
/// pins) reads as transport-open-but-not-alive rather than connected. The
/// window is generous relative to ArduPilot's 1 Hz HEARTBEAT so a single
/// dropped frame never flips the state. "Presence is not proof": an open
/// transport is necessary but not sufficient to declare the FC connected.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(4);

/// How long a link opened without probe evidence (the fallback-baud open of a
/// port that stayed silent through the whole baud sweep) may stay open without
/// a HEARTBEAT or MSP traffic before the run loop closes it and sweeps again.
/// A silent UART never errors or reaches EOF, so without this the router would
/// sit on the wrong port for the life of the process.
const UNPROVEN_LINK_TIMEOUT: Duration = Duration::from_secs(HEARTBEAT_TIMEOUT.as_secs() * 3);

/// How long a sighting of MSP traffic keeps the `msp_detected` link hint armed.
/// Generous relative to the read cadence so a steady MSP stream holds the hint,
/// and the hint ages out on its own once the byte stream goes quiet.
const MSP_HINT_TTL: Duration = Duration::from_secs(5);

/// How long an armed flag read off an MSP status reply stays current. With no
/// poller on the proxy the FC sends no status, so the flag ages out to unknown.
const MSP_ARMED_TTL: Duration = Duration::from_secs(5);

/// The rolling window over which MSP frame starts are accumulated before the
/// link hint is armed. Requiring two starts inside this window (rather than a
/// single byte match) rejects a stray `$M`/`$X` that lands inside a MAVLink
/// payload.
const MSP_WINDOW: Duration = Duration::from_secs(2);

/// Frame fan-out channel capacity (raw frames awaiting consumers).
const FRAME_CHANNEL_CAP: usize = 1024;

/// Cadence floor for the parameter-cache disk write while a `PARAM_REQUEST_LIST`
/// sweep is downloading. A sweep delivers hundreds of `PARAM_VALUE` frames back
/// to back and the cache is written whole-file, so a write per parameter would be
/// hundreds of rewrites of the same document. See
/// [`FcConnection::record_param`] for why a change OUTSIDE a sweep does not wait
/// for this.
const PARAM_SAVE_DEBOUNCE: Duration = Duration::from_secs(2);

/// The inter-arrival gap above which an ATTITUDE counts as late.
///
/// Chosen as the period of the slowest cadence a rate loop could be closed at
/// rather than as a target: at 20 Hz a gap past 50 ms means a frame was
/// genuinely skipped, not merely jittered. It bounds a COUNTER, so a value that
/// turns out to be wrong makes the count less interesting, never the aircraft
/// less safe.
const ATTITUDE_DEADLINE: std::time::Duration = std::time::Duration::from_millis(50);

/// A `std::sync` lock that survives a poisoned holder: every value behind one
/// here stays valid whatever panicked, and a panic on the FC path would take
/// the link down with it.
pub(crate) fn locked<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The FC serial link plus its shared state. Cheap to wrap in an `Arc`; every
/// method takes `&self` and uses interior mutability so the run loop and the
/// periodic sender tasks share one connection.
///
/// The per-link state is grouped by what drives it, each group with its own
/// methods beside the code that uses it: [`LinkIo`] (the writer, the one
/// async lock, with its TX watchdog and link generation), [`FcIdentity`]
/// (what the open link is, published once per open), [`Liveness`] (the
/// HEARTBEAT and MSP evidence) and [`Scheduler`] (the request cadences). No
/// `std::sync` lock in them is held across an `.await`.
pub struct FcConnection {
    cfg: MavlinkConfig,
    state: std::sync::Arc<Mutex<VehicleState>>,
    params: std::sync::Arc<Mutex<ParamCache>>,
    /// Inbound MAVLink frame fan-out.
    ///
    /// Carries [`RxFrame`] (refcounted [`Bytes`] plus the host receive time),
    /// not `Vec<u8>`: one frame goes to the IPC socket task, the aux tee, the
    /// relayed-vehicle projection, the sensor lane and one task per connected
    /// GCS proxy client, so with a `Vec` the per-frame allocation count grew
    /// with the number of attached consumers. The bytes are unchanged — a frame
    /// is still forwarded verbatim.
    frame_tx: broadcast::Sender<RxFrame>,
    /// Every MAVLink write a client sent toward the FC (after the gates), for
    /// the mission mirror's view of transfers and pause commands it cannot see
    /// on `frame_tx`. Lossy: a lagging reader drops the oldest.
    client_tap: broadcast::Sender<Bytes>,
    /// Raw FC->host byte lane. Populated only for an MSP FC (Betaflight/iNav),
    /// whose FC->host bytes are MSP responses, not MAVLink frames, so they never
    /// appear on `frame_tx` (extract_frames yields nothing). Empty for a MAVLink
    /// FC. The direct-GCS proxies subscribe to both lanes and forward whichever
    /// carries bytes, so a polling MSP GCS receives the FC's responses while the
    /// MAVLink frame path stays byte-unchanged.
    raw_tx: broadcast::Sender<Bytes>,
    // pub(crate): visible crate-wide only so a sibling module's tests (e.g.
    // aux_uplink_consumer's) can install a fake writer and assert what
    // send_bytes actually wrote, the same way connection::send_scheduler's
    // own tests already do from inside this module.
    pub(crate) io: LinkIo,
    seq: AtomicU8,
    /// FC system id learned from inbound heartbeats (default 1 = ArduPilot).
    target_system: AtomicU8,
    /// FC component id latched from the same heartbeat as `target_system`.
    target_component: AtomicU8,
    /// True once a real autopilot HEARTBEAT has latched `target_system` and
    /// `target_component` on this process. Until then the default 1/1 is a
    /// guess, and anything that must address the vehicle exactly (the fleet
    /// uplink filter, the swarm setpoint lane) refuses to act on it.
    fc_identity_latched: AtomicBool,
    // pub(crate): same reasoning as `io` above — a sibling module's tests
    // need to mark a fake link live.
    pub(crate) connected: AtomicBool,
    /// Cumulative count of MAVLink frames decoded off the flight controller
    /// link (every checksum-valid frame the read loop extracts, plus the demo
    /// loop's synthetic frames). Published on the state snapshot as
    /// `fc_frames_decoded`; the supervisor judges this service's work on its
    /// deltas while the transport is open, because the process's own I/O keeps
    /// moving on timers even when the FC reader has wedged.
    fc_frames_decoded: AtomicU64,
    /// Cumulative client frames dropped because this node is a visor and they
    /// were flight actions (see [`visor_gate`]).
    visor_flight_frames_dropped: AtomicU64,
    /// When the last visor drop was logged, nanoseconds since `epoch` (0 never).
    visor_drop_logged_at: AtomicU64,
    /// Set by [`Self::open`] when the link it returned was opened at the
    /// fallback baud without any probe evidence (no HEARTBEAT, no MSP). Such a
    /// link is torn down by [`Self::run`] if it proves nothing within
    /// [`UNPROVEN_LINK_TIMEOUT`], so a silent port cannot hold the router.
    opened_unproven: AtomicBool,
    /// True once the current session saw a vehicle HEARTBEAT or MSP traffic.
    /// Reset at the start of every session.
    link_proven: AtomicBool,
    /// True when the most recent open attempt FAILED to establish a transport
    /// (the socket/serial device could not be opened at all). Drives the
    /// `source_unreachable` link hint: a configured (non-auto) source whose
    /// endpoint never opens is an unreachable / wrong endpoint, not merely a
    /// silent FC. Set false the moment a transport opens; the run loop owns it.
    open_failed: AtomicBool,
    /// What the open link is (port label, baud, serial device, MSP firmware
    /// family), replaced whole on every open and cleared on teardown. Read
    /// through `borrow`, so the forwarding path checks the firmware family
    /// without an async lock or a copy.
    identity: tokio::sync::watch::Sender<FcIdentity>,
    /// ADOS-time nanoseconds ([`Self::clock`]) of the vehicle's last streamed
    /// frame (any but its HEARTBEAT) or the link's open. An atomic: it is
    /// stamped per frame on the hottest path and read by the stream cadence.
    last_msg_at: AtomicU64,
    /// The monotonic origin of the visor drop-log rate limit (wall time).
    epoch: Instant,
    /// ADOS time for the control lanes (see [`crate::clock`]).
    clock: crate::clock::RouterClock,
    /// Whether the vehicle's most recent frame carried a MAVLink 2 signature:
    /// the FC answers signed, so it has a signing key and drops the unsigned
    /// frames this router originates on every link but channel 0.
    fc_signed: AtomicBool,
    /// How evenly ATTITUDE arrives from the flight controller.
    ///
    /// ATTITUDE specifically because it is the fastest thing the autopilot
    /// volunteers and the one a rate loop would have to close against, so its
    /// cadence -- not the aggregate message rate -- is what decides whether a
    /// loop over this link is viable. Measured always rather than behind a
    /// flag: the numbers are needed before anything is built on them, and a
    /// measurement taken only once someone remembers to ask has no history.
    attitude_cadence: std::sync::Mutex<crate::cadence::InboundCadence>,
    /// The FC's HEARTBEAT and MSP evidence on the current link.
    liveness: Liveness,
    /// The stream, banner, landed-state and parameter request cadences.
    sched: Scheduler,
    /// The ground station's aux-uplink sender, when this node is relaying a
    /// linked drone rather than driving a local flight controller. `None` on
    /// a drone (which always has, or is trying to reach, a real FC writer)
    /// and on a ground station before the receive chain has come up. See
    /// [`Self::send_bytes`] for how this becomes the fallback destination for
    /// a client's outbound MAVLink.
    aux_uplink: Mutex<Option<crate::aux_uplink::AuxUplinkSender>>,
    /// The PIC-arbiter injector gate, built only where the arbiter runs (see
    /// `MavlinkConfig::injector_arbitration_active`); `None` means declared
    /// injectors are not gated on this node. A `std::sync::Mutex` held only
    /// for the synchronous verdict, which does no file I/O.
    injector_gate: Option<std::sync::Mutex<injector_gate::InjectorGateCache>>,
    /// Background reader of the PIC sidecar and pairing file the gate and the
    /// swarm loop consume. Started by [`Self::run_gate_feed`].
    gate_feed: std::sync::Arc<injector_gate::GateFeed>,
    /// The single writer the parameter cache is persisted through, newest
    /// snapshot wins.
    param_persister: ParamPersister,
    /// Route-aware forwarding state (`mavlink.route_aware`); inert when off.
    routes: std::sync::Arc<crate::routing::RouteHub>,
    /// Agent-held signing of this node's own frames (`mavlink.agent_signing`).
    agent_signing: crate::signing::AgentSigning,
    /// Capture marker and IMU-stream fallback state the stream cadence reads.
    sensor_streams: imu_fallback::SensorStreams,
    /// Frames each consumer of the fan-out skipped by falling behind it.
    lagged: std::sync::Arc<crate::edge_counts::EdgeCounts>,
    /// Client frames per edge that never reached the FC (`note_undelivered`).
    undelivered: crate::edge_counts::EdgeCounts,
    /// Which requested streams arrive, per message id (`send_scheduler::StreamWatch`).
    stream_watch: send_scheduler::StreamWatch,
    /// When a client last used the flight controller ([`client_use`]).
    client_use: client_use::ClientUse,
    /// Which client connection's sticks each vehicle takes ([`stick_latch`]).
    sticks: stick_latch::StickLatch,
}

impl FcConnection {
    /// Build a connection sharing the given state + param cache, on wall time.
    pub fn new(
        cfg: MavlinkConfig,
        state: std::sync::Arc<Mutex<VehicleState>>,
        params: std::sync::Arc<Mutex<ParamCache>>,
    ) -> std::sync::Arc<Self> {
        Self::with_clock(cfg, state, params, crate::clock::RouterClock::wall())
    }

    /// [`Self::new`] with the control lanes on `clock` (the service passes the
    /// one it also gave the vehicle state).
    pub fn with_clock(
        cfg: MavlinkConfig,
        state: std::sync::Arc<Mutex<VehicleState>>,
        params: std::sync::Arc<Mutex<ParamCache>>,
        clock: crate::clock::RouterClock,
    ) -> std::sync::Arc<Self> {
        let (frame_tx, _) = broadcast::channel(FRAME_CHANNEL_CAP);
        let (raw_tx, _) = broadcast::channel(FRAME_CHANNEL_CAP);
        let (client_tap, _) = broadcast::channel(FRAME_CHANNEL_CAP);
        let gate_feed = std::sync::Arc::new(injector_gate::GateFeed::new());
        let injector_gate = cfg
            .injector_arbitration_active()
            .then(|| std::sync::Mutex::new(injector_gate::InjectorGateCache::new(&gate_feed)));
        let routes = crate::routing::RouteHub::new(cfg.route_aware);
        let agent_signing = crate::signing::AgentSigning::from_config(cfg.agent_signing);
        std::sync::Arc::new(Self {
            cfg,
            state,
            params,
            frame_tx,
            client_tap,
            raw_tx,
            io: LinkIo::new(),
            seq: AtomicU8::new(0),
            target_system: AtomicU8::new(1),
            target_component: AtomicU8::new(1),
            fc_identity_latched: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            fc_frames_decoded: AtomicU64::new(0),
            visor_flight_frames_dropped: AtomicU64::new(0),
            visor_drop_logged_at: AtomicU64::new(0),
            opened_unproven: AtomicBool::new(false),
            link_proven: AtomicBool::new(false),
            open_failed: AtomicBool::new(false),
            identity: tokio::sync::watch::channel(FcIdentity::default()).0,
            last_msg_at: AtomicU64::new(0),
            epoch: Instant::now(),
            clock,
            fc_signed: AtomicBool::new(false),
            attitude_cadence: std::sync::Mutex::new(crate::cadence::InboundCadence::new(
                ATTITUDE_DEADLINE,
            )),
            liveness: Liveness::default(),
            sched: Scheduler::new(),
            aux_uplink: Mutex::new(None),
            injector_gate,
            gate_feed,
            param_persister: ParamPersister::new(),
            routes,
            agent_signing,
            sensor_streams: imu_fallback::SensorStreams::default(),
            lagged: std::sync::Arc::default(),
            undelivered: crate::edge_counts::EdgeCounts::default(),
            stream_watch: send_scheduler::StreamWatch::default(),
            client_use: client_use::ClientUse::default(),
            sticks: stick_latch::StickLatch::default(),
        })
    }
}

mod discovery;
mod ingest;
pub use {ingest::LinkSession, transport::BoxedWriteHalf};
mod lidar_exclusion;
mod reader;
mod status;

#[cfg(test)]
mod crsf_exclusion_tests;

#[cfg(test)]
mod lidar_exclusion_tests;

#[cfg(test)]
mod command_gate_tests;

#[cfg(test)]
mod liveness_tests;

#[cfg(test)]
mod passthrough_tests;
