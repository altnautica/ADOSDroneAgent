//! The request cadences' shared state, the banner request and the parameter
//! sweep ticks, on ADOS time ([`crate::clock`]): the FC they pace is the
//! simulator's on a simulated node, so its intervals and deadlines are counted
//! in sim time.

use super::own_acks::OwnAcks;
use super::streams::{StreamAsk, STREAM_DEFAULT};
use super::*;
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
    /// Stream requests waiting for their tick (`tick_streams`).
    pub(crate) stream_queue: std::sync::Mutex<std::collections::VecDeque<StreamAsk>>,
    /// The router's own commands awaiting an ACK.
    pub(crate) own_acks: OwnAcks,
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
            stream_queue: std::sync::Mutex::default(),
            own_acks: OwnAcks::default(),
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

    /// The link dropped: the next link's parameter sweep starts afresh, and so
    /// does a stream table that was only partly requested.
    pub(crate) fn end_link(&self) {
        self.param_priming.store(false, Ordering::Relaxed);
        *locked(&self.param_sweep_started) = None;
        *locked(&self.param_last_request) = None;
        self.param_last_cached_count.store(0, Ordering::Relaxed);
        self.own_acks.end_link();
        let mut queue = locked(&self.stream_queue);
        if !queue.is_empty() {
            queue.clear();
            *locked(&self.last_stream_req) = None;
        }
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
        if !self.takes_requests() {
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
        if !self.takes_requests() {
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
    /// parameter-sweep requests, in that order, after counting the earlier ones
    /// that went unanswered.
    pub async fn request_tick(&self) {
        self.sched.own_acks.expire(self.clock.now());
        self.tick_streams().await;
        self.tick_banner_request().await;
        self.tick_landed_state_request().await;
        self.tick_param_sweep().await;
    }
}

/// Wall time between start-gate reports.
const START_GATE_EVERY: Duration = Duration::from_millis(100);
