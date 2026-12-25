//! UDP receive-queue backlog watchdog.

use super::*;
use crate::video_queue::VideoQueue;

/// How often the video queue is looked at. As fast as the bitrate controller
/// ticks, so each of its ticks judges a reading of its own.
pub(super) const RECVQ_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long the transmitter may show no read before a deep queue counts as not
/// draining. Its totals move once a second, so one poll can miss a step.
pub(super) const RECVQ_DRAIN_GRACE: Duration = Duration::from_secs(3);
/// Dropped packets per hundred offered that count as congestion on their own.
const DROP_PERCENT: u64 = 5;

/// Everything the receive-queue watchdog observes about the world outside its
/// own state machine: the kernel queue depth and the data plane's own totals it
/// cross-checks, the monotonic clock its sustained-window arithmetic runs on,
/// and the wait between polls. Behind this seam a scenario is a list of values;
/// [`ProcSignals`] is the production implementation.
pub trait RecvqSignals: Send + Sync {
    /// The data plane's cumulative stats totals — the evidence that it is
    /// actually emptying the socket rather than merely still being alive.
    fn totals(&self) -> TxPlaneTotals;

    /// Kernel receive-queue depth in bytes for `port`.
    fn udp_recvq(&self, port: u16) -> impl Future<Output = Option<u64>> + Send;

    /// Wait one poll interval. Raced against the cancel notification by the
    /// caller, so an implementation that never completes simply parks the
    /// watchdog until it is cancelled.
    fn wait(&self, interval: Duration) -> impl Future<Output = ()> + Send;

    /// Read the monotonic clock. Called once per poll; every window in the loop
    /// is measured against that single reading.
    fn now(&self) -> Instant;
}

/// The production [`RecvqSignals`]: the data plane's own stats totals, the real
/// `/proc/net/udp` depth, the real tokio timer, the real monotonic clock.
#[derive(Debug, Clone)]
pub struct ProcSignals {
    pub(super) stats: Arc<TxPlaneCounters>,
}

impl RecvqSignals for ProcSignals {
    fn totals(&self) -> TxPlaneTotals {
        self.stats.totals()
    }

    async fn udp_recvq(&self, port: u16) -> Option<u64> {
        read_udp_recvq(port).await
    }

    async fn wait(&self, interval: Duration) {
        tokio::time::sleep(interval).await;
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Watch the UDP 5600 kernel receive queue. Returns when the queue has been
/// deeper than `queue` allows for 15s **while `wfb_tx` is not draining it**.
/// Updates the shared counters with the live `tx_video_stalled` and
/// `tx_video_backpressured` flags, the last observed queue depth, and the
/// stall-kill count on fire.
///
/// A deep queue on its own is not evidence of a wedge. Two very different
/// conditions produce the same queue depth:
///
/// - **Wedged**: `wfb_tx` has stopped reading the socket; its ingress total is
///   flat. Killing it is the correct and only recovery.
/// - **Backpressured**: `wfb_tx` is reading as fast as the air allows, but the
///   encoder is offering more than the current MCS and FEC can carry; its
///   ingress total advances. Killing it drops the link for a full radio-group
///   respawn and leaves the encoder still over-feeding, so the queue refills and
///   the kill repeats on a fixed period. Backpressure is the bitrate ladder's to
///   resolve, and is logged periodically.
///
/// A transmitter that keeps up with its socket but drops what it read (the
/// userspace planes, whose queue is the radio driver's) is backpressured too.
pub async fn video_recvq_watchdog(
    stats: Arc<TxPlaneCounters>,
    queue: VideoQueue,
    counters: CounterHandle,
    cancel: Shutdown,
) -> WatchdogFired {
    video_recvq_watchdog_with(ProcSignals { stats }, queue, counters, cancel).await
}

/// [`video_recvq_watchdog`] with its view of the outside world supplied. The
/// public entry point above is this function with [`ProcSignals`]; tests drive
/// it with a scripted one.
pub async fn video_recvq_watchdog_with<S: RecvqSignals>(
    signals: S,
    queue: VideoQueue,
    counters: CounterHandle,
    cancel: Shutdown,
) -> WatchdogFired {
    let mut high_since: Option<Instant> = None;
    let mut progress = IngressProgress::new(signals.now(), signals.totals());
    let mut last_backpressure_log = signals.now() - BACKPRESSURE_LOG_INTERVAL;

    loop {
        tokio::select! {
            _ = signals.wait(RECVQ_POLL_INTERVAL) => {}
            _ = cancel.wait() => return WatchdogFired::Cancelled,
        }
        // One clock reading per poll, so every window below is measured against
        // the same instant and a slow tick cannot make two of them disagree.
        let now = signals.now();
        let q = signals.udp_recvq(5600).await.unwrap_or(0);
        progress.observe(now, signals.totals());

        let tick = recvq_tick_decision(
            q,
            queue.backlog_bytes(),
            progress.draining(now),
            progress.dropping,
        );
        {
            let mut c = counters.lock().await;
            c.tx_video_recvq_bytes = q;
            // Report a stall only for a genuine wedge. A backpressured link is
            // busy, not stalled, and a surface that calls it stalled trains the
            // operator to ignore the flag that also means a real wedge.
            c.tx_video_stalled = tick == RecvqTick::Wedged;
            c.tx_video_backpressured = tick == RecvqTick::Backpressured;
        }

        match tick {
            RecvqTick::Wedged => {
                let since = *high_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= RECVQ_SUSTAINED_THRESHOLD {
                    tracing::warn!(
                        queue_bytes = q,
                        "wfb_tx_video_recvq_kill: queue sustained with no drain progress"
                    );
                    counters.lock().await.tx_video_stall_kills += 1;
                    return WatchdogFired::RecvqBacklog;
                }
            }
            RecvqTick::Backpressured => {
                // The process is working through the backlog, so a kill would
                // interrupt real progress. Reset the wedge timer: a kill must
                // require a fresh uninterrupted window of genuinely-stuck ticks.
                high_since = None;
                if now.saturating_duration_since(last_backpressure_log) >= BACKPRESSURE_LOG_INTERVAL
                {
                    tracing::warn!(
                        queue_bytes = q,
                        dropping = progress.dropping,
                        "wfb_tx_video_backpressured: draining, offered rate exceeds link capacity"
                    );
                    last_backpressure_log = now;
                }
            }
            RecvqTick::Clear => high_since = None,
        }
    }
}

/// What the transmitter's own totals say about its ingress.
struct IngressProgress {
    prev: TxPlaneTotals,
    read_at: Instant,
    /// The last stats interval dropped more than [`DROP_PERCENT`] of what was
    /// offered. Held until the next stats line.
    dropping: bool,
}

impl IngressProgress {
    fn new(now: Instant, totals: TxPlaneTotals) -> Self {
        Self {
            prev: totals,
            read_at: now,
            dropping: false,
        }
    }

    fn observe(&mut self, now: Instant, totals: TxPlaneTotals) {
        if totals.lines == self.prev.lines {
            return;
        }
        if totals.bytes_in > self.prev.bytes_in {
            self.read_at = now;
        }
        let offered = totals.packets_in.saturating_sub(self.prev.packets_in);
        let dropped = totals
            .packets_dropped
            .saturating_sub(self.prev.packets_dropped);
        self.dropping = dropped * 100 > offered * DROP_PERCENT;
        self.prev = totals;
    }

    /// Whether the transmitter read anything within [`RECVQ_DRAIN_GRACE`].
    fn draining(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.read_at) < RECVQ_DRAIN_GRACE
    }
}

/// What one receive-queue poll concludes. Split out as a pure decision so the
/// wedge-versus-backpressure rule is testable without a live `/proc`, matching
/// [`aux_tick_decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecvqTick {
    /// Below the backlog threshold. Nothing to do.
    Clear,
    /// Deep, but `wfb_tx` is reading it; or it reads and then drops. Healthy and
    /// saturated: report, never restart.
    Backpressured,
    /// Deep with no read progress. Sustained, this is a wedge.
    Wedged,
}

/// Classify one poll. `draining` is whether the data plane is reading its
/// ingress, `dropping` whether it drops a real share of what it is offered.
pub(super) fn recvq_tick_decision(
    queue_bytes: u64,
    backlog_bytes: u64,
    draining: bool,
    dropping: bool,
) -> RecvqTick {
    let deep = queue_bytes > backlog_bytes;
    match (deep, draining) {
        (true, false) => RecvqTick::Wedged,
        (true, true) => RecvqTick::Backpressured,
        (false, true) if dropping => RecvqTick::Backpressured,
        (false, _) => RecvqTick::Clear,
    }
}

/// Read the UDP receive-queue depth for a given port from `/proc/net/udp`.
/// Returns the queue depth in bytes (hex `rx_queue` field from the kernel).
pub(super) async fn read_udp_recvq(port: u16) -> Option<u64> {
    // The port is in hex in /proc/net/udp, big-endian.
    let port_hex = format!("{:04X}", port);
    let raw = tokio::fs::read_to_string("/proc/net/udp").await.ok()?;
    for line in raw.lines().skip(1) {
        // Format: sl  local_address rem_address   st tx_queue:rx_queue ...
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        // local_address is "addr:port" in hex; we match the port suffix.
        if cols[1].ends_with(&format!(":{}", port_hex)) {
            // tx_queue:rx_queue — we want rx_queue (right side of colon).
            if let Some(q) = cols[4].split(':').nth(1) {
                return u64::from_str_radix(q, 16).ok();
            }
        }
    }
    Some(0)
}
