//! Per-link bookkeeping on [`FcConnection`]: the write side ([`LinkIo`]) with
//! the link generation that keeps a stale write failure from tearing down a
//! healthy replacement link, what the open link is ([`FcIdentity`]), the
//! stream-activity clock, the signing observation, and the PIC gate entry
//! points.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_protocol::ipc::InjectorClaim;
use ados_protocol::mavlink::is_signed;
use ados_protocol::shutdown::Shutdown;
use tokio::sync::{watch, Mutex};

use super::msp_gate::MspGate;
use super::send_scheduler::TxLiveness;
use super::transport::{fc_variant_for_port, BoxedWriteHalf};
use super::FcConnection;

/// Whether a canonical serial device is the FC's own USB port (a CDC-ACM
/// node). ArduPilot exempts that link (channel 0) from signing enforcement.
pub(crate) fn device_is_usb(device: &str) -> bool {
    std::path::Path::new(device)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("ttyACM"))
}

/// The canonical device path for a serial port label, or `None` for a network
/// source (`tcp:`/`udp:`/`udpin:` labels) or a path that does not resolve.
pub(crate) async fn canonical_fc_device(port: &str) -> Option<String> {
    if !port.starts_with('/') {
        return None;
    }
    tokio::fs::canonicalize(port)
        .await
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// The FC write side. The writer is the connection's one async lock, held
/// across a bounded write (see [`FcConnection::send_bytes_bounded`]); beside
/// it sit the TX byte counter and reference sample the watchdog judges it by,
/// and the link generation a write failure is recorded against.
pub(crate) struct LinkIo {
    pub(crate) writer: Mutex<Option<BoxedWriteHalf>>,
    /// Monotonic count of bytes successfully written to the flight controller.
    ///
    /// The quantity the TX watchdog takes deltas of. A live writer and an
    /// unreturned future are not evidence that bytes are moving; a counter that
    /// advances is, and the unconditional 1 Hz companion heartbeat is what makes
    /// "flat" unambiguous rather than merely quiet.
    pub(super) tx_bytes: AtomicU64,
    /// Reference sample for the TX watchdog's rolling window. Taken only
    /// under the writer lock, never held across an `.await`.
    pub(super) tx_liveness: std::sync::Mutex<TxLiveness>,
    /// Keeps MAVLink out of the stream to an FC that speaks MSP. Taken only
    /// under the writer lock, so it sees the writes in wire order.
    pub(super) msp_gate: std::sync::Mutex<MspGate>,
    /// Generation of the installed writer, bumped under the writer lock each
    /// time the run loop installs one. See [`Self::reconnect`].
    link_gen: AtomicU64,
    /// Raised by a write failure or the TX watchdog to ask the run loop
    /// to tear down the current link and re-open it (installing a fresh
    /// writer). Carries the link generation the failure happened on, so a
    /// failure recorded against a link that is already gone cannot tear down
    /// its healthy replacement. `None` until the first failure.
    reconnect: watch::Sender<Option<u64>>,
}

impl LinkIo {
    pub(super) fn new() -> Self {
        Self {
            writer: Mutex::new(None),
            tx_bytes: AtomicU64::new(0),
            tx_liveness: std::sync::Mutex::new(TxLiveness::new()),
            msp_gate: std::sync::Mutex::default(),
            link_gen: AtomicU64::new(0),
            reconnect: watch::channel(None).0,
        }
    }

    /// Install a new link's writer (`None` for a source whose command-down
    /// direction is gated closed) and return the link's generation, bumped
    /// under the writer lock.
    pub(super) async fn install(&self, writer: Option<BoxedWriteHalf>) -> u64 {
        let mut slot = self.writer.lock().await;
        *slot = writer;
        *super::locked(&self.msp_gate) = MspGate::default();
        self.next_link_gen()
    }

    /// Drop the writer: the link is gone or shutting down.
    pub(super) async fn clear(&self) {
        *self.writer.lock().await = None;
    }

    /// Whether a writer is installed.
    pub(super) async fn has_writer(&self) -> bool {
        self.writer.lock().await.is_some()
    }

    /// Bump the link generation. Call with the writer lock held, at the moment
    /// a writer (or deliberately none) is installed for a new link.
    pub(super) fn next_link_gen(&self) -> u64 {
        self.link_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// The current link generation.
    pub(super) fn link_gen(&self) -> u64 {
        self.link_gen.load(Ordering::Acquire)
    }

    /// Ask the run loop to rebuild the link that was current at `generation`.
    pub(super) fn request_reconnect(&self, generation: u64) {
        self.reconnect.send_replace(Some(generation));
    }

    /// Resolves once a reconnect was requested for link `generation`.
    /// Requests recorded against an older generation are ignored, so a write
    /// failure that raced a read EOF cannot tear down the link that replaced
    /// the one it failed on.
    pub(super) async fn reconnect_requested(&self, generation: u64) {
        let mut rx = self.reconnect.subscribe();
        loop {
            if *rx.borrow_and_update() == Some(generation) {
                return;
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// What the open FC link is, published on the connection's identity watch:
/// replaced whole when a link opens and cleared when it drops. Not the
/// autopilot's MAVLink `(system, component)` id, which
/// [`FcConnection::learned_fc_identity`] latches off its HEARTBEAT.
#[derive(Debug, Clone, Default)]
pub(crate) struct FcIdentity {
    /// The last opened link's port label (a device path, a `tcp:`/`udp:`/
    /// `udpin:` spec, or `demo`), kept after the link drops.
    pub(super) port: String,
    /// Its baud; 0 for a network source and the demo.
    pub(super) baud: u32,
    /// The FC firmware family identified from the opened port's USB
    /// descriptor (`betaflight` / `inav`), or `None` for a MAVLink / unknown
    /// FC. An MSP FC is silent over USB until polled, so it never emits the
    /// heartbeat the alive gate needs; the USB product string is the passive,
    /// reliable signal that the attached FC is an MSP board.
    pub(super) fc_variant: Option<Arc<str>>,
    /// The canonical device path of the open serial FC link (symlinks such as
    /// `/dev/serial0` resolved). `None` for a network source or no link.
    pub(super) fc_device: Option<String>,
}

impl FcIdentity {
    /// The identity of a link just opened on `port` at `baud`.
    pub(super) async fn opened(port: &str, baud: u32) -> Self {
        Self {
            port: port.to_string(),
            baud,
            fc_variant: fc_variant_for_port(port).map(Arc::from),
            fc_device: canonical_fc_device(port).await,
        }
    }

    /// The hardware-free demo source's identity.
    pub(super) fn demo() -> Self {
        Self {
            port: "demo".to_string(),
            ..Self::default()
        }
    }

    /// The link dropped: no device and no firmware family any more. The port
    /// label and baud stay as the last link's.
    pub(super) fn close(&mut self) {
        self.fc_variant = None;
        self.fc_device = None;
    }
}

impl FcConnection {
    /// The FC firmware family identified from the opened port's USB descriptor
    /// (`betaflight` / `inav`), or `None` for a MAVLink / unknown FC.
    pub fn fc_variant(&self) -> Option<Arc<str>> {
        self.identity.borrow().fc_variant.clone()
    }

    /// Whether the open link's FC is an MSP board (Betaflight/iNav), so a
    /// client's bytes go to it raw rather than as MAVLink frames. Read per
    /// forwarded batch: a borrow of the identity, nothing copied.
    pub fn is_msp_fc(&self) -> bool {
        self.identity.borrow().fc_variant.is_some()
    }

    /// Whether the open link's FC speaks MSP and must get no MAVLink: its USB
    /// descriptor names an MSP board, or it sent MSP and no vehicle HEARTBEAT
    /// has decoded since.
    pub fn speaks_msp(&self) -> bool {
        self.is_msp_fc() || self.liveness.lock().msp_at.is_some()
    }

    /// The last opened link's port label.
    pub fn port(&self) -> String {
        self.identity.borrow().port.clone()
    }

    /// Whether the link is the hardware-free demo source.
    pub(super) fn is_demo(&self) -> bool {
        self.identity.borrow().port == "demo"
    }

    pub fn baud(&self) -> u32 {
        self.identity.borrow().baud
    }

    /// The canonical device path of the open serial FC link, `None` for a
    /// network source or no link.
    pub fn fc_device(&self) -> Option<String> {
        self.identity.borrow().fc_device.clone()
    }

    /// ADOS time for the control lanes: the swarm setpoint loop, the FC
    /// request ticks and the inbound-activity clock below.
    pub fn clock(&self) -> &crate::clock::RouterClock {
        &self.clock
    }

    /// Stamp the stream-activity clock, on ADOS time: the link opened, or the
    /// vehicle sent a streamed frame (anything but its HEARTBEAT).
    pub(super) fn stamp_last_msg(&self) {
        self.last_msg_at
            .store(self.clock.now_ns(), Ordering::Relaxed);
    }

    /// ADOS time since the vehicle's last streamed frame: on a node following
    /// the simulator a paused simulator idles nothing, and a link the
    /// simulator runs at N× goes stale after the same sim time as at 1×.
    pub(super) fn last_msg_idle(&self) -> Duration {
        let at = self.last_msg_at.load(Ordering::Relaxed);
        Duration::from_nanos(self.clock.now_ns().saturating_sub(at))
    }

    /// Record whether the vehicle's latest frame was signed, and what that says
    /// about the keys the agent holds.
    pub(super) fn note_vehicle_frame(&self, frame: &[u8]) {
        self.fc_signed.store(is_signed(frame), Ordering::Relaxed);
        self.agent_signing().observe(frame);
    }

    /// Whether the vehicle's latest frame carried a MAVLink 2 signature.
    pub fn fc_signed(&self) -> bool {
        self.fc_signed.load(Ordering::Relaxed)
    }

    /// Whether the FC is likely dropping this node's own frames (the router's
    /// stream-rate requests, parameter sweep and swarm setpoints, the control
    /// front's commands, the pilot's): it answers signed, so it holds a key,
    /// and the link is a serial link other than its USB port, where an
    /// ArduPilot FC enforces signing. `None` when there is no open serial link
    /// to judge (unmeasured). `false` while the agent signs them, unless the FC
    /// was seen signing with a key the agent does not hold.
    pub fn agent_commands_unsigned_rejected_risk(&self) -> Option<bool> {
        if !self.transport_open() {
            return None;
        }
        let usb = device_is_usb(self.identity.borrow().fc_device.as_deref()?);
        if self.agent_signing().accepted() {
            return Some(false);
        }
        Some(self.fc_signed() && !usb)
    }

    /// Run the PIC/pairing feed until `cancel`. The gate and the swarm loop
    /// read its samples; no command path reads the files itself.
    pub async fn run_gate_feed(&self, cancel: Shutdown) {
        self.gate_feed.clone().run(cancel).await;
    }

    /// Whether this node gates declared injectors.
    pub fn injector_arbitration_state(&self) -> &'static str {
        self.cfg.injector_arbitration_state()
    }

    /// Whether a declared injector's command is refused right now. Always
    /// false where no gate is built (no local arbiter). A poisoned lock is
    /// recovered: the cache inside is valid, and a panic here would take the
    /// FC path down.
    pub(super) fn injector_refused_now(&self, claim: &InjectorClaim) -> bool {
        match &self.injector_gate {
            Some(gate) => super::locked(gate).refused(claim),
            None => false,
        }
    }

    /// Whether the PIC arbiter refuses the swarm layer right now. Only a
    /// present, fresh PIC sidecar can refuse it; with none (a drone, which
    /// runs no arbiter) the swarm layer keeps its own gates alone.
    pub fn swarm_refused_by_pic(&self) -> bool {
        pic_refuses_swarm(self.gate_feed.fresh_pic_view(Instant::now()).as_ref())
    }
}

/// The swarm layer's PIC verdict. It is an autonomous injector named `swarm`:
/// refused while anyone else holds the claim. An absent view (no sidecar, or a
/// stale one) does not refuse it, unlike a declared plugin injector, because
/// the swarm layer runs on drones where no arbiter exists.
pub(crate) fn pic_refuses_swarm(view: Option<&ados_link_model::pic_view::PicView>) -> bool {
    view.is_some_and(|v| ados_link_model::pic_view::injector_refused(Some(v), Some("swarm")))
}

#[cfg(test)]
mod tests;
