//! Read-only link status accessors the state publish and REST layer read, and
//! the FC liveness evidence ([`Liveness`]) they judge the link by.

use super::*;

/// Steady time for FC heartbeat liveness on a wall-clock node: wall time,
/// read through Tokio's clock. In a service it is `Instant::now()`; under the
/// in-process simulation's paused runtime (`tests/dst`) it advances with the
/// simulated time, so a heartbeat timeout is exercised without waiting it out.
pub(super) fn steady_now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// The FC's liveness evidence on the current link: its last HEARTBEAT, MSP
/// traffic seen in place of one, and an MSP FC's armed flag. One `std::sync`
/// lock, held only to stamp or read and never across an `.await`; the whole
/// of it resets when the link drops, so nothing carries across sessions.
#[derive(Debug, Default)]
pub(crate) struct Liveness(std::sync::Mutex<Evidence>);

/// What [`Liveness`] holds.
#[derive(Debug, Default)]
pub(crate) struct Evidence {
    /// When the last vehicle HEARTBEAT decoded, on
    /// [`FcConnection::liveness_now`]'s clock. Distinct from `last_msg_at`,
    /// which bumps on the vehicle's streamed frames and never on a HEARTBEAT.
    /// Drives the heartbeat-freshness gate that decides whether the link is
    /// alive, not merely transport-open.
    pub(crate) heartbeat_at: Option<Instant>,
    /// When MSP frame starts were last seen on the inbound byte stream while
    /// no HEARTBEAT was decoding (wall time). Drives the `msp_detected` link
    /// hint: an FC whose serial port is configured for MSP rather than
    /// MAVLink emits these, so the operator can be told the link speaks the
    /// wrong protocol. Cleared by a real HEARTBEAT.
    pub(crate) msp_at: Option<Instant>,
    /// Whether the MSP-detected condition was logged for the current MSP
    /// episode, so the warning fires once per episode rather than every read.
    pub(crate) msp_warned: bool,
    /// The MSP FC's armed flag from the last status reply a proxy poller drew
    /// (`MSP_STATUS(_EX)` / `MSP2_INAV_STATUS`), with when it was read (wall
    /// time). Observe-only.
    pub(crate) msp_armed: Option<(bool, Instant)>,
}

impl Liveness {
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, Evidence> {
        locked(&self.0)
    }

    /// A vehicle HEARTBEAT decoded at `at`. It clears any MSP suspicion, so a
    /// link that started noisy (or recovered) reads as healthy at once, and
    /// re-arms the once-per-episode warning for any future MSP episode.
    pub(crate) fn note_heartbeat(&self, at: Instant) {
        let mut e = self.lock();
        e.heartbeat_at = Some(at);
        e.msp_at = None;
        e.msp_warned = false;
    }

    /// MSP traffic seen at `at` with no live HEARTBEAT. True the first time
    /// in an episode, when the caller logs it.
    pub(crate) fn note_msp(&self, at: Instant) -> bool {
        let mut e = self.lock();
        e.msp_at = Some(at);
        !std::mem::replace(&mut e.msp_warned, true)
    }

    /// An MSP status reply read at `at` said the FC is `armed`.
    pub(crate) fn note_msp_armed(&self, armed: bool, at: Instant) {
        self.lock().msp_armed = Some((armed, at));
    }

    pub(crate) fn heartbeat_at(&self) -> Option<Instant> {
        self.lock().heartbeat_at
    }

    /// The link dropped: forget everything it showed, so the next link reads
    /// as not alive until a real HEARTBEAT arrives on it.
    pub(crate) fn reset(&self) {
        *self.lock() = Evidence::default();
    }
}

impl FcConnection {
    /// Whether the FC transport is open: the serial node / network socket has
    /// been opened and not yet torn down. This is NOT proof the FC is talking —
    /// see [`Self::mavlink_alive`]. Kept distinct so a consumer can render
    /// "port open, no MAVLink" separately from "no port".
    pub fn transport_open(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// The route-aware forwarding hub.
    pub fn routes(&self) -> &std::sync::Arc<crate::routing::RouteHub> {
        &self.routes
    }

    /// Capture marker and IMU-stream fallback state (see [`imu_fallback`]).
    pub fn sensor_streams(&self) -> &imu_fallback::SensorStreams {
        &self.sensor_streams
    }

    /// The resolved agent profile this router runs under.
    pub fn profile(&self) -> &str {
        &self.cfg.profile
    }

    /// The agent-held signing state.
    pub fn agent_signing(&self) -> &crate::signing::AgentSigning {
        &self.agent_signing
    }

    /// Now on the clock FC heartbeat liveness counts: the FC's own on a node
    /// following the simulator (`simulation.clock: sim`, the router's ADOS
    /// time), so a lockstep run held at a grant (its FC silent because it is
    /// not stepped) does not read as a lost link while a real silence of
    /// [`HEARTBEAT_TIMEOUT`] of sim time does; [`steady_now`] otherwise.
    pub(super) fn liveness_now(&self) -> Instant {
        if self.clock.source() == "sim" {
            self.clock.now()
        } else {
            steady_now()
        }
    }

    /// Cumulative MAVLink frames decoded off the flight-controller link since
    /// the process started. Never reset, so a consumer takes deltas.
    pub fn frames_decoded(&self) -> u64 {
        self.fc_frames_decoded.load(Ordering::Relaxed)
    }

    /// Requested streams (message ids) the FC left unanswered three asks in
    /// a row while its other streams flowed: given up as unsupported until
    /// one arrives. The router status publishes them (`fc_streams_unsupported`).
    pub fn fc_streams_unsupported(&self) -> Vec<u32> {
        self.stream_watch.unsupported()
    }

    /// The flight controller's `(system, component)` id as latched from its
    /// own HEARTBEAT, or `None` before one has been seen on this process.
    ///
    /// The fleet assigns each aircraft its own system id, so the MAVLink
    /// convention of "the autopilot is 1/1" is wrong on every drone but one.
    /// Callers that address the vehicle use this, never a constant.
    pub fn learned_fc_identity(&self) -> Option<(u8, u8)> {
        if !self.fc_identity_latched.load(Ordering::Acquire) {
            return None;
        }
        Some((
            self.target_system.load(Ordering::Relaxed),
            self.target_component.load(Ordering::Relaxed),
        ))
    }

    /// Record the autopilot's identity from one of its HEARTBEATs.
    ///
    /// Once latched, the router publishes the pair as `fc_system_id` /
    /// `fc_component_id` in the state snapshot extras, so the control plane
    /// addresses the vehicle by the id it actually heartbeats with.
    pub fn latch_fc_identity(&self, system_id: u8, component_id: u8) {
        self.target_system.store(system_id, Ordering::Relaxed);
        self.target_component.store(component_id, Ordering::Relaxed);
        self.fc_identity_latched.store(true, Ordering::Release);
    }

    pub fn heartbeat_age_s(&self) -> Option<f64> {
        self.liveness.heartbeat_at().map(|t| {
            self.liveness_now()
                .saturating_duration_since(t)
                .as_secs_f64()
        })
    }
    /// Whether a fresh HEARTBEAT has decoded within [`HEARTBEAT_TIMEOUT`] (on
    /// [`Self::liveness_now`]'s clock). The
    /// demo loop has no real HEARTBEAT clock but drives synthetic telemetry, so
    /// it reports alive whenever the transport is open (the port label `demo`).
    pub fn mavlink_alive(&self) -> bool {
        if self.is_demo() {
            return self.connected.load(Ordering::Relaxed);
        }
        self.liveness
            .heartbeat_at()
            .is_some_and(|t| self.liveness_now().saturating_duration_since(t) < HEARTBEAT_TIMEOUT)
    }
    /// The gated truth: the FC is connected only when the transport is open AND
    /// a fresh HEARTBEAT has been decoded. "Presence is not proof" — an open
    /// serial port at a configured baud is not enough; the autopilot must be
    /// talking. Replaces the old transport-open-only `connected()` for the
    /// published `fc_connected` extra.
    pub fn connected(&self) -> bool {
        self.transport_open() && self.mavlink_alive()
    }
    /// A human-actionable hint about why the FC link is not alive, computed from
    /// the current liveness plus recent MSP evidence:
    ///
    ///   - `none` — the link is alive (or a demo run, or there is no transport),
    ///     so there is nothing to explain.
    ///   - `msp_detected` — the transport is open, no HEARTBEAT decoded, and MSP
    ///     frame starts were seen on the byte stream within the recent window:
    ///     the FC is configured for MSP, not MAVLink, on this port. The operator
    ///     fix is to set the FC's serial-port protocol to MAVLink.
    ///   - `no_heartbeat` — the transport is open, no HEARTBEAT decoded, and no
    ///     MSP traffic was seen: a wrong baud, an unpowered / not-yet-booted FC,
    ///     wrong wiring, or a serial protocol other than MAVLink/MSP.
    ///   - `source_unreachable` — the transport is NOT open and a configured
    ///     (non-auto) source failed to open: the configured endpoint (a wrong /
    ///     down `tcp:`/`udp:` host or an absent serial device) is unreachable.
    ///     The operator fix is the source config, not plugging in an FC.
    ///
    /// Derived (not latched) so it self-corrects: the moment a HEARTBEAT decodes
    /// it reads `none`, the MSP evidence ages out via [`MSP_HINT_TTL`], and the
    /// unreachable flag clears the moment a transport opens.
    pub fn link_hint(&self) -> &'static str {
        if self.is_demo() || self.mavlink_alive() {
            return "none";
        }
        if !self.transport_open() {
            // A configured (non-auto) source whose last open attempt failed is
            // an unreachable / wrong endpoint — the operator's fix is the source
            // config, not "plug in an FC". Auto-discovery stays silent: with no
            // configured endpoint there is nothing to be unreachable.
            if self.open_failed.load(Ordering::Relaxed) && self.source() != "auto" {
                return "source_unreachable";
            }
            return "none";
        }
        // A Betaflight/iNav FC identified by its USB descriptor speaks MSP, not
        // MAVLink, and is silent until polled — so it never trips the passive
        // byte sniff below. The descriptor is the reliable signal that "no
        // heartbeat" is really "this is an MSP FC", not a broken link.
        if self.is_msp_fc() {
            return "msp_detected";
        }
        let msp_recent = self
            .liveness
            .lock()
            .msp_at
            .is_some_and(|t| t.elapsed() < MSP_HINT_TTL);
        if msp_recent {
            "msp_detected"
        } else {
            "no_heartbeat"
        }
    }

    /// The MSP FC's armed flag from a status reply read within
    /// `MSP_ARMED_TTL`, or `None` when no poller has drawn one lately (unknown,
    /// never "disarmed").
    pub fn msp_armed(&self) -> Option<bool> {
        self.liveness
            .lock()
            .msp_armed
            .filter(|(_, at)| at.elapsed() < super::MSP_ARMED_TTL)
            .map(|(armed, _)| armed)
    }
    /// The configured FC transport class for the snapshot: `serial`, `udp`,
    /// `tcp`, or `auto` (empty `serial_port` → discovery). Derived from the
    /// config's `source` field, falling back to the shape of `serial_port` for a
    /// config that predates the explicit field (a `udp:`/`tcp:` prefix is a
    /// network transport; a non-empty path is serial; empty is auto-detect).
    ///
    /// A resolved MAVLink-over-ELRS ingest owns the source slot first and
    /// reports its live carrier class — `serial` for the module's USB-serial
    /// port, `udp` for the WiFi-backpack listen. Both are true statements
    /// about the open transport; the provenance (the `radio.crsf` block) is
    /// visible on the port label (`fc_port` = the pinned device / the
    /// `udpin:` bind) and on the RC lane's own status surface.
    pub fn source(&self) -> &'static str {
        match self.cfg.crsf_mavlink_source() {
            Some(CrsfMavlinkSource::Serial { .. }) => return "serial",
            Some(CrsfMavlinkSource::BackpackUdp { .. }) => return "udp",
            None => {}
        }
        match self.cfg.source.trim().to_ascii_lowercase().as_str() {
            "serial" => "serial",
            "udp" => "udp",
            "tcp" => "tcp",
            "auto" => "auto",
            // Unset / unknown: infer from the connection string shape.
            _ => {
                let port = self.cfg.serial_port.trim();
                if port.is_empty() {
                    "auto"
                } else if port.starts_with("udp:") {
                    "udp"
                } else if port.starts_with("tcp:") {
                    "tcp"
                } else {
                    "serial"
                }
            }
        }
    }
    /// Whether the resolved FC source is the MAVLink-over-ELRS ingest with its
    /// host->FC command-down direction gated closed (telemetry-only). True
    /// ONLY when the source is a [`CrsfMavlinkSource`] AND the explicit
    /// `radio.crsf.mavlink_command_enabled` marker is off — the default and
    /// only current state. Every other FC source (serial / UDP / TCP /
    /// discovery) returns false, so their command paths are untouched. When
    /// true, [`Self::run`] installs no writer, so the send scheduler's
    /// heartbeat, stream requests, param sweep, and any forwarded client bytes
    /// are all suppressed for this source (send_bytes is a no-op with no
    /// writer). Setting the marker flips this false, restoring the writer for
    /// the bench gate. Because `open()` resolves a `CrsfMavlinkSource` iff
    /// `crsf_mavlink_source()` is `Some`, this predicate is exactly "the open
    /// transport is that source AND its command marker is off".
    ///
    /// Surfaced on the FC status snapshot (`fc_command_down_gated`) so a status
    /// consumer can report "telemetry connected, commands gated" honestly: with
    /// no writer a GCS command over this source is silently dropped, and a plain
    /// `fc_connected: true` would mislead the operator into thinking it reached
    /// the FC.
    pub fn command_down_gated(&self) -> bool {
        self.cfg.crsf_mavlink_source().is_some() && !self.cfg.crsf_mavlink_command_enabled
    }
    /// Install the aux-uplink sender a ground station uses in place of a local
    /// FC writer. Called once, from the daemon's aux wiring, only when this node is a
    /// ground station — a drone always has (or is trying to open) its own FC
    /// writer and must never fall back to radiating a client's bytes onto its
    /// own aux uplink transmitter.
    pub async fn set_aux_uplink(&self, sender: crate::aux_uplink::AuxUplinkSender) {
        *self.aux_uplink.lock().await = Some(sender);
    }
    pub fn param_priming(&self) -> bool {
        self.sched.param_priming.load(Ordering::Relaxed)
    }
    pub fn param_sweep_timed_out(&self) -> bool {
        self.sched.param_sweep_timed_out.load(Ordering::Relaxed)
    }
    pub fn param_sweep_send_failed(&self) -> bool {
        self.sched.param_sweep_send_failed.load(Ordering::Relaxed)
    }

    /// The current attitude-arrival cadence.
    ///
    /// Exposed so the measurement can be read by whatever is asking -- a
    /// periodic emitter, a diagnostic, or a test -- rather than only existing
    /// inside the read loop that produces it.
    pub fn attitude_cadence(&self) -> crate::cadence::CadenceSnapshot {
        locked(&self.attitude_cadence).snapshot()
    }

    /// Forget the attitude timing history, keeping the cumulative counters.
    ///
    /// Called when the link drops so the gap spanning an outage does not land
    /// in a distribution that otherwise describes milliseconds.
    pub fn reset_attitude_cadence(&self) {
        locked(&self.attitude_cadence).reset_stream();
    }
}
