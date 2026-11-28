//! The periodic stream cadence, banner request and parameter sweep ticks, on
//! ADOS time ([`crate::clock`]): the FC they pace is the simulator's on a
//! simulated node, so its intervals and deadlines are counted in sim time.

use super::*;
use crate::connection::imu_fallback::{MSG_HIGHRES_IMU, MSG_RAW_IMU, RAW_IMU_FALLBACK_HZ};
use crate::connection::locked;
use ados_protocol::shutdown::Shutdown;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// The FC identity (system id, component id) each vehicle-addressed request
/// lane last went to. Until an autopilot HEARTBEAT latches the identity
/// nothing is sent (a request to the default 1/1 misses every FC on another
/// id); the first latch, or an FC answering on another id, makes the lane
/// re-send at once instead of at its next cadence tick.
#[derive(Debug, Default)]
pub(crate) struct RequestTargets {
    streams: Option<(u8, u8)>,
    banner: Option<(u8, u8)>,
    landed: Option<(u8, u8)>,
}

/// One request lane in [`RequestTargets`].
#[derive(Debug, Clone, Copy)]
pub(crate) enum RequestLane {
    Streams,
    Banner,
    Landed,
}

/// The FC request cadences: the adaptive stream refresh, the banner retry,
/// the parameter sweep with the flags the GCS spinner reads, the
/// landed-state request, and where each lane last went. Every stamp is ADOS
/// time ([`crate::clock::RouterClock::now`]). `std::sync` locks, held only to
/// read or stamp, never across a send.
pub(crate) struct Scheduler {
    pub(crate) stream_interval: std::sync::Mutex<Duration>,
    pub(crate) last_stream_req: std::sync::Mutex<Option<Instant>>,
    /// When the firmware banner was last requested (see
    /// `tick_banner_request`); `None` before the first request.
    pub(crate) last_banner_req: std::sync::Mutex<Option<Instant>>,
    pub(crate) param_priming: AtomicBool,
    pub(crate) param_sweep_timed_out: AtomicBool,
    pub(crate) param_sweep_send_failed: AtomicBool,
    pub(crate) param_last_request: std::sync::Mutex<Option<Instant>>,
    pub(crate) param_sweep_started: std::sync::Mutex<Option<Instant>>,
    /// Param cache size as of the last time the sweep checked whether it was
    /// due to send. Lets `tick_param_sweep` tell "genuinely stalled" apart
    /// from "a client's own PARAM_REQUEST_LIST is actively feeding the
    /// cache" — see the comment at its use site.
    pub(crate) param_last_cached_count: AtomicUsize,
    /// Once-per-link-up EXTENDED_SYS_STATE request (`tick_landed_state_request`).
    pub(crate) landed_state_req: std::sync::Mutex<LandedStateRequest>,
    /// Where each FC-addressed request lane last went.
    pub(crate) request_targets: std::sync::Mutex<RequestTargets>,
}

impl Scheduler {
    pub(crate) fn new() -> Self {
        Self {
            stream_interval: std::sync::Mutex::new(STREAM_DEFAULT),
            last_stream_req: std::sync::Mutex::new(None),
            last_banner_req: std::sync::Mutex::new(None),
            param_priming: AtomicBool::new(false),
            param_sweep_timed_out: AtomicBool::new(false),
            param_sweep_send_failed: AtomicBool::new(false),
            param_last_request: std::sync::Mutex::new(None),
            param_sweep_started: std::sync::Mutex::new(None),
            param_last_cached_count: AtomicUsize::new(0),
            landed_state_req: std::sync::Mutex::new(LandedStateRequest::default()),
            request_targets: std::sync::Mutex::new(RequestTargets::default()),
        }
    }

    /// The link dropped: the next link's parameter sweep starts afresh.
    pub(crate) fn end_link(&self) {
        self.param_priming.store(false, Ordering::Relaxed);
        *locked(&self.param_sweep_started) = None;
        *locked(&self.param_last_request) = None;
        self.param_last_cached_count.store(0, Ordering::Relaxed);
    }
}

impl FcConnection {
    /// Record that `lane` now addresses `fc`; true when that moved its target
    /// (the first request after the latch, or a new FC identity).
    pub(super) fn retarget(&self, lane: RequestLane, fc: (u8, u8)) -> bool {
        let mut t = locked(&self.sched.request_targets);
        let slot = match lane {
            RequestLane::Streams => &mut t.streams,
            RequestLane::Banner => &mut t.banner,
            RequestLane::Landed => &mut t.landed,
        };
        slot.replace(fc) != Some(fc)
    }

    /// Adaptive stream request. Picks the interval from how long the vehicle
    /// has streamed nothing but its HEARTBEAT (a stalled link, or an FC that
    /// rebooted and forgot its intervals, re-requests fast; a streaming link
    /// relaxes toward the max), then re-sends the per-message rates when the
    /// interval elapses. Between those, a stream missing while the others flow
    /// is asked for on its own (`StreamWatch`), and given up as unsupported
    /// after three unanswered asks.
    /// Nothing is requested before the FC identity is latched; the first latch
    /// and an identity change re-request at once, addressed to the FC.
    ///
    /// `#[allow(deprecated)]`: the `legacy_stream_request` branch below builds a
    /// spec-superseded `REQUEST_DATA_STREAM` on purpose; the branch comment says
    /// why.
    #[allow(deprecated)]
    pub async fn tick_streams(&self) {
        if !self.transport_open() {
            return;
        }
        let Some(fc) = self.learned_fc_identity() else {
            return;
        };
        let idle = self.last_msg_idle();
        let interval = {
            let mut interval = locked(&self.sched.stream_interval);
            *interval = if idle >= STREAM_STALL {
                STREAM_MIN
            } else if idle <= STREAM_HEALTHY {
                (*interval + STREAM_STEP).min(STREAM_MAX)
            } else {
                *interval
            };
            *interval
        };
        // The table follows the profile and the capture marker; within the
        // capture table HIGHRES_IMU gives way to RAW_IMU when the FC never
        // answered it. A change of either re-requests at once, and every
        // stream the new table no longer asks for is handed back to the FC's
        // default rate (interval 0): the FC otherwise keeps streaming it at
        // the old rate, and a stop (-1) would also kill the default streams
        // ArduPilot sends from its SRx parameters until the FC reboots.
        let now = self.clock.now();
        let rates = stream_rates(&self.cfg.profile, self.sensor_streams.capture_active());
        let capture_table = rates.iter().any(|&(id, _)| id == MSG_HIGHRES_IMU);
        let raw = capture_table && self.sensor_streams.poll(now);
        let table: Vec<(u32, f32)> = rates
            .iter()
            .map(|&(id, hz)| {
                if raw && id == MSG_HIGHRES_IMU {
                    (MSG_RAW_IMU, RAW_IMU_FALLBACK_HZ)
                } else {
                    (id, hz)
                }
            })
            .collect();
        let retargeted = self.retarget(RequestLane::Streams, fc);
        let changed = retargeted || self.sensor_streams.changed(&table);
        let due = changed
            || locked(&self.sched.last_stream_req).is_none_or(|t| self.clock.since(t) >= interval);
        let flowing = idle < STREAM_STALL;
        if !due {
            // One stream missing while the rest flow (a request the link
            // lost, a stream the FC dropped): ask for just that one, without
            // waiting out the relaxed refresh. A stalled link is the whole
            // table's business, above.
            if flowing {
                for msg_id in self.stream_watch.reask(now) {
                    if let Some(&(_, hz)) = table.iter().find(|&&(id, _)| id == msg_id) {
                        self.send_message_interval(fc, msg_id, 1_000_000.0 / hz)
                            .await;
                    }
                }
            }
            return;
        }
        for &(msg_id, rate_hz) in &table {
            self.send_message_interval(fc, msg_id, 1_000_000.0 / rate_hz)
                .await;
        }
        for msg_id in self.sensor_streams.dropped_by(&table) {
            self.send_message_interval(fc, msg_id, 0.0).await;
        }
        self.sensor_streams.requested(capture_table, &table, now);
        self.stream_watch.requested(&table, now, flowing);
        // The legacy `REQUEST_DATA_STREAM` groups, off by default.
        //
        // This used to be sent unconditionally, on the assumption that a firmware
        // honors either the interval requests above or the legacy groups but never
        // both. Measured MAVLink ingest on ArduPilot was 66.5 frames/s against the
        // 29 Hz the interval requests sum to — consistent with ArduPilot honoring
        // BOTH paths and streaming roughly twice the telemetry that was asked for,
        // on a radio link whose airtime is the binding constraint for a fleet.
        // Default-off therefore halves the request traffic and the ingest it
        // provokes.
        //
        // The flag, not a deletion, because the legacy path is the ONLY one iNav /
        // Betaflight / pre-4.1 ArduPilot honor: if a firmware turns out to answer
        // only `REQUEST_DATA_STREAM`, its ingest collapses instead of halving, and
        // setting `mavlink.legacy_stream_request: true` is the rollback.
        if self.cfg.legacy_stream_request {
            for &(stream_id, rate_hz) in STREAM_GROUPS {
                let req = MavMessage::REQUEST_DATA_STREAM(REQUEST_DATA_STREAM_DATA {
                    target_system: fc.0,
                    target_component: fc.1,
                    req_stream_id: stream_id,
                    req_message_rate: rate_hz,
                    start_stop: 1,
                });
                self.send_msg(&req).await;
            }
        }
        *locked(&self.sched.last_stream_req) = Some(self.clock.now());
    }

    /// `MAV_CMD_SET_MESSAGE_INTERVAL` for `msg_id` to the FC `fc` (system id,
    /// component id): `interval_us` between messages, 0 to restore the FC's
    /// default rate, or -1 to stop the message.
    pub(super) async fn send_message_interval(&self, fc: (u8, u8), msg_id: u32, interval_us: f32) {
        let cmd = MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            target_system: fc.0,
            target_component: fc.1,
            command: MavCmd::MAV_CMD_SET_MESSAGE_INTERVAL,
            confirmation: 0,
            param1: msg_id as f32,
            param2: interval_us,
            param3: 0.0,
            param4: 0.0,
            param5: 0.0,
            param6: 0.0,
            param7: 0.0,
        });
        self.send_msg(&cmd).await;
    }

    /// Until ArduPilot's banner has named its firmware, ask for it every
    /// [`BANNER_RETRY`]. A warm parameter cache sends no PARAM_REQUEST_LIST
    /// (the other thing that provokes the banner), and until it arrives a
    /// copter-typed heartbeat cannot be told from a QuadPlane, so no flight
    /// mode can be named or commanded. Its own fixed cadence rather than the
    /// stream refresh's, which relaxes to tens of seconds on a healthy link and
    /// left a freshly connected copter unidentified for that long. Sent only
    /// once the FC identity is latched, to that identity; an identity change
    /// asks at once.
    pub async fn tick_banner_request(&self) {
        if !self.transport_open() {
            return;
        }
        let Some(fc) = self.learned_fc_identity() else {
            return;
        };
        let unidentified = {
            let s = self.state.lock().await;
            s.firmware.is_none()
                && s.autopilot == MavAutopilot::MAV_AUTOPILOT_ARDUPILOTMEGA as i64
                && !s.last_heartbeat.is_empty()
        };
        if !unidentified {
            return;
        }
        let retargeted = self.retarget(RequestLane::Banner, fc);
        {
            let mut last = locked(&self.sched.last_banner_req);
            if !retargeted && last.is_some_and(|t| self.clock.since(t) < BANNER_RETRY) {
                return;
            }
            *last = Some(self.clock.now());
        }
        let cmd = MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            target_system: fc.0,
            target_component: fc.1,
            command: MavCmd::MAV_CMD_DO_SEND_BANNER,
            confirmation: 0,
            param1: 0.0,
            param2: 0.0,
            param3: 0.0,
            param4: 0.0,
            param5: 0.0,
            param6: 0.0,
            param7: 0.0,
        });
        self.send_msg(&cmd).await;
    }

    /// Parameter sweep with the priming/timeout flags the GCS spinner reads.
    /// Rate-limited to one PARAM_REQUEST_LIST per [`PARAM_RATE_LIMIT`]; flips
    /// the timeout flag when the deadline passes with no parameters cached.
    pub async fn tick_param_sweep(&self) {
        if !self.transport_open() {
            return;
        }
        // Progress check: clear priming once the cache is fully populated.
        let cached = self.params.lock().await.count();
        let expected = self.state.lock().await.param_count.max(0) as usize;
        if expected > 0 && cached >= expected {
            self.sched.param_priming.store(false, Ordering::Relaxed);
            self.sched
                .param_sweep_timed_out
                .store(false, Ordering::Relaxed);
            return;
        }
        let due = locked(&self.sched.param_last_request)
            .is_none_or(|t| self.clock.since(t) >= PARAM_RATE_LIMIT);
        if !due {
            // While priming and past the deadline with nothing cached, flag the timeout.
            if self.sched.param_priming.load(Ordering::Relaxed) && cached == 0 {
                let started = *locked(&self.sched.param_sweep_started);
                if let Some(started) = started {
                    if self.clock.since(started) >= PARAM_DEADLINE {
                        self.sched
                            .param_sweep_timed_out
                            .store(true, Ordering::Relaxed);
                    }
                }
            }
            return;
        }

        // `due` only means PARAM_RATE_LIMIT has elapsed since our own last
        // sweep send — it says nothing about whether the download actually
        // needs help. Compare the cache size now against its size the last
        // time we checked: if it grew at all in that window, something (our
        // own prior sweep response still landing, or a downstream client's
        // own PARAM_REQUEST_LIST) is genuinely still making progress, and
        // injecting a competing PARAM_REQUEST_LIST here would livelock it —
        // the FC tracks queued-parameter state PER LINK, not per requester,
        // so a second request on this link restarts its enumeration from
        // index 0, undoing exactly the progress that is happening. Only fire
        // once the cache has genuinely stalled across a full rate-limit
        // window, which is what this housekeeping sweep exists to recover
        // from in the first place.
        let last_cached = self
            .sched
            .param_last_cached_count
            .swap(cached, Ordering::Relaxed);
        if cached > last_cached {
            return;
        }

        let target = self.target_system.load(Ordering::Relaxed);
        let req = MavMessage::PARAM_REQUEST_LIST(PARAM_REQUEST_LIST_DATA {
            target_system: target,
            target_component: 1,
        });
        let ok = self.send_msg(&req).await;
        self.sched
            .param_sweep_send_failed
            .store(!ok, Ordering::Relaxed);
        self.sched.param_priming.store(true, Ordering::Relaxed);
        let now = self.clock.now();
        *locked(&self.sched.param_last_request) = Some(now);
        let mut started = locked(&self.sched.param_sweep_started);
        if started.is_none() {
            *started = Some(now);
        }
    }

    /// Run [`Self::request_tick`] once a second of ADOS time until `cancel`.
    /// Under lockstep the lane reports done until its next tick once a
    /// tick's FC writes are sent, and it gates the run's start
    /// ([`Self::report_start_gate`]).
    pub async fn run_request_ticks(&self, cancel: Shutdown) {
        let lane = self.clock.lane();
        let mut tick = self.clock.interval(Duration::from_secs(1));
        // The gate is read on wall time: the simulator holds sim time (and
        // the sim interval above) while it waits for it.
        let mut gate = ados_time::steady_interval(START_GATE_EVERY);
        loop {
            if let Some(l) = &lane {
                l.done_until(&tick);
            }
            tokio::select! {
                _ = tick.tick() => self.request_tick().await,
                _ = gate.tick(), if lane.is_some() => {
                    if let Some(l) = &lane {
                        self.report_start_gate(l);
                    }
                }
                _ = cancel.wait() => break,
            }
        }
    }

    /// The FC link as the gate of a lockstep run's start (`simclock.v1`
    /// `DONE_GATE`): attached while the FC transport is open, ready once a
    /// fresh HEARTBEAT has been heard on it (`fc_connected`, what the bench
    /// waits for before it flies). A detached agent (its FC target a closed
    /// port) is neither, so the run holds its start.
    pub fn report_start_gate(&self, lane: &ados_time::Participant) {
        lane.gate(self.transport_open(), self.connected());
    }

    /// One request tick: the stream cadence, banner, landed-state and
    /// parameter-sweep requests, in that order.
    pub async fn request_tick(&self) {
        self.tick_streams().await;
        self.tick_banner_request().await;
        self.tick_landed_state_request().await;
        self.tick_param_sweep().await;
    }
}

/// Wall time between start-gate reports.
const START_GATE_EVERY: Duration = Duration::from_millis(100);
