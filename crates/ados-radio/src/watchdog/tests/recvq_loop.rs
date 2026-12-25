//! The receive-queue watchdog's loop, over scripted counters and a virtual clock.

use super::*;

/// One scripted kernel counter. It yields the next value each time the
/// watchdog samples it and holds the final value once the script runs out,
/// so a scenario only has to spell out the polls that matter.
struct Scripted {
    values: Vec<Option<u64>>,
    reads: usize,
}

impl Scripted {
    fn new(values: Vec<Option<u64>>) -> Self {
        assert!(!values.is_empty(), "a scripted counter needs a first value");
        Self { values, reads: 0 }
    }

    fn sample(&mut self) -> Option<u64> {
        let v = self.values[self.reads.min(self.values.len() - 1)];
        self.reads += 1;
        v
    }
}

fn flat(v: u64) -> Vec<Option<u64>> {
    vec![Some(v)]
}

fn ramp(start: u64, step: u64, n: usize) -> Vec<Option<u64>> {
    (0..n).map(|i| Some(start + step * i as u64)).collect()
}

/// A scripted stand-in for `/proc` and the clock, so a scenario can be put in
/// front of the receive-queue watchdog and its verdict asserted.
///
/// Virtual time advances by exactly one poll interval per poll, which is what
/// the real loop sees on an idle board, and the wait returns immediately so a
/// 15 s sustained window costs no wall time. Once the scenario's poll budget
/// is spent the wait parks forever and fires `spent`: the watchdog then ends
/// only by cancellation, which is how a scenario proves that it did *not*
/// kill.
struct FakeSignals {
    queue: std::sync::Mutex<Scripted>,
    ingress: std::sync::Mutex<Scripted>,
    clock: std::sync::Mutex<Instant>,
    polls: std::sync::atomic::AtomicUsize,
    budget: usize,
    last_port: std::sync::atomic::AtomicU32,
    spent: std::sync::Arc<tokio::sync::Notify>,
}

impl FakeSignals {
    fn new(queue: Vec<Option<u64>>, ingress: Vec<Option<u64>>, budget: usize) -> Arc<Self> {
        Arc::new(Self {
            queue: std::sync::Mutex::new(Scripted::new(queue)),
            ingress: std::sync::Mutex::new(Scripted::new(ingress)),
            // Start the virtual clock an hour in so the loop's initial
            // `now() - BACKPRESSURE_LOG_INTERVAL` cannot underflow the
            // monotonic clock on a freshly booted machine.
            clock: std::sync::Mutex::new(Instant::now() + Duration::from_secs(3600)),
            polls: std::sync::atomic::AtomicUsize::new(0),
            budget,
            last_port: std::sync::atomic::AtomicU32::new(0),
            spent: std::sync::Arc::new(tokio::sync::Notify::new()),
        })
    }

    fn polls(&self) -> usize {
        self.polls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn last_port(&self) -> u32 {
        self.last_port.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl RecvqSignals for Arc<FakeSignals> {
    /// One stats line per look, as a healthy transmitter prints.
    fn totals(&self) -> TxPlaneTotals {
        let mut ingress = self.ingress.lock().unwrap();
        let bytes_in = ingress.sample().unwrap_or(0);
        TxPlaneTotals {
            lines: ingress.reads as u64,
            bytes_in,
            ..TxPlaneTotals::default()
        }
    }

    async fn udp_recvq(&self, port: u16) -> Option<u64> {
        self.last_port
            .store(port as u32, std::sync::atomic::Ordering::SeqCst);
        self.queue.lock().unwrap().sample()
    }

    async fn wait(&self, interval: Duration) {
        let n = self.polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n >= self.budget {
            self.spent.notify_one();
            std::future::pending::<()>().await;
        }
        *self.clock.lock().unwrap() += interval;
    }

    fn now(&self) -> Instant {
        *self.clock.lock().unwrap()
    }
}

/// A queue far deeper than any limit in use.
const DEEP_QUEUE: u64 = 3_127_808;

/// Run a scenario that is expected NOT to kill: drive it until its poll
/// budget is spent, hand the counters to the caller to assert on, then cancel
/// and confirm the watchdog left by the cancel arm rather than by a kill.
async fn run_until_spent(signals: Arc<FakeSignals>, counters: CounterHandle) -> WatchdogFired {
    let cancel = Shutdown::new();
    let spent = signals.spent.clone();
    let mut handle = tokio::spawn(video_recvq_watchdog_with(
        signals,
        VideoQueue::default(),
        counters,
        cancel.clone(),
    ));
    tokio::select! {
        // The watchdog left before the scenario ran out of polls, which for
        // these scenarios means it killed. Hand that verdict back so the
        // caller's assertion fails on the spot, rather than waiting forever
        // for a poll budget that will now never be spent.
        verdict = &mut handle => return verdict.expect("watchdog task panicked"),
        _ = spent.notified() => {}
    }
    cancel.trigger();
    handle.await.expect("watchdog task panicked")
}

#[tokio::test]
async fn a_live_process_reading_nothing_is_killed_after_the_sustained_window() {
    // The failure this watchdog exists for: `wfb_tx` is alive, the socket is
    // filling, and it has stopped reading. Process liveness proves nothing —
    // only the ingress counter does, and it is flat.
    let signals = FakeSignals::new(flat(DEEP_QUEUE), flat(500), 50);
    let counters = new_counters();
    let cancel = Shutdown::new();

    let queue = VideoQueue::default();
    let fired = video_recvq_watchdog_with(signals.clone(), queue, counters.clone(), cancel).await;

    assert_eq!(fired, WatchdogFired::RecvqBacklog);
    let c = *counters.lock().await;
    assert_eq!(c.tx_video_stall_kills, 1, "the kill must be counted once");
    assert!(c.tx_video_stalled, "a wedge must report as stalled");
    assert!(!c.tx_video_backpressured);
    assert_eq!(c.tx_video_recvq_bytes, DEEP_QUEUE);
    assert_eq!(
        signals.last_port(),
        5600,
        "the video ingress port is watched"
    );

    // The count is the point: the transmitter gets the 3 s drain grace, then a
    // full uninterrupted 15 s window at the 1 s cadence. A kill any sooner would
    // mean the window shrank.
    assert_eq!(signals.polls(), 18);
}

#[tokio::test]
async fn a_deep_queue_that_is_being_drained_is_never_killed() {
    // Same depth as the wedge above, but the process is reading. This is a
    // saturated link, not a stuck one: killing it drops the link, resets the
    // bitrate ladder and leaves the encoder still over-feeding, so the queue
    // refills and the kill repeats forever.
    let signals = FakeSignals::new(flat(DEEP_QUEUE), ramp(500, 40_000, 200), 150);
    let counters = new_counters();

    // 150 s of virtual time, ten times the sustained window.
    let fired = run_until_spent(signals.clone(), counters.clone()).await;

    assert_eq!(fired, WatchdogFired::Cancelled);
    let c = *counters.lock().await;
    assert_eq!(c.tx_video_stall_kills, 0, "backpressure must never kill");
    assert!(
        !c.tx_video_stalled,
        "a busy link reported as stalled trains the operator to ignore the flag"
    );
    assert!(c.tx_video_backpressured);
    assert_eq!(c.tx_video_recvq_bytes, DEEP_QUEUE);
}

/// The threshold follows the encoder ceiling down: a depth that is 100 ms of
/// video at the top rung is over 300 ms at the rescue rung.
#[tokio::test]
async fn the_backlog_threshold_follows_the_ceiling() {
    let depth = 50_000;
    for (kbps, backed_up) in [(4000, false), (1200, true)] {
        let queue = VideoQueue::default();
        queue.set_rate_kbps(kbps);
        let signals = FakeSignals::new(flat(depth), ramp(500, 40_000, 20), 12);
        let counters = new_counters();
        let cancel = Shutdown::new();
        let spent = signals.spent.clone();
        let run = tokio::spawn(video_recvq_watchdog_with(
            signals,
            queue,
            counters.clone(),
            cancel.clone(),
        ));
        spent.notified().await;
        cancel.trigger();
        assert_eq!(run.await.unwrap(), WatchdogFired::Cancelled);
        assert_eq!(counters.lock().await.tx_video_backpressured, backed_up);
    }
}

#[tokio::test]
async fn a_shallow_queue_is_healthy_and_raises_no_flag() {
    let shallow = backlog() / 4;
    let signals = FakeSignals::new(flat(shallow), ramp(500, 40_000, 20), 12);
    let counters = new_counters();

    let fired = run_until_spent(signals, counters.clone()).await;

    assert_eq!(fired, WatchdogFired::Cancelled);
    let c = *counters.lock().await;
    assert_eq!(c.tx_video_stall_kills, 0);
    assert!(!c.tx_video_stalled);
    assert!(!c.tx_video_backpressured);
    assert_eq!(
        c.tx_video_recvq_bytes, shallow,
        "the depth is reported even when nothing is wrong"
    );
}

#[tokio::test]
async fn one_draining_poll_restarts_the_wedge_window() {
    // Two flat stretches of 14 s spread either side of a single read: never 15 s
    // stuck without a break. A kill here would mean the watchdog is accumulating
    // stuck polls instead of requiring a continuous window, and a process that
    // reads in bursts would be killed while it was still working.
    let stretch = |v: u64| std::iter::repeat_n(Some(v), 15);
    let signals = FakeSignals::new(
        flat(DEEP_QUEUE),
        stretch(500).chain(stretch(600)).collect(),
        29,
    );
    let counters = new_counters();

    let fired = run_until_spent(signals, counters.clone()).await;

    assert_eq!(fired, WatchdogFired::Cancelled);
    assert_eq!(counters.lock().await.tx_video_stall_kills, 0);
}

#[tokio::test]
async fn a_restarted_data_plane_recovers_and_is_not_killed_again() {
    // The whole point of the kill: the caller respawns the radio group and a
    // fresh watchdog runs against the new process. The queue drains, the new
    // PID reads, and the stall flag must clear — while the kill count, which
    // the sidecar and heartbeat surface as churn, keeps accumulating.
    let counters = new_counters();

    let wedged = FakeSignals::new(flat(DEEP_QUEUE), flat(500), 50);
    let queue = VideoQueue::default();
    let fired = video_recvq_watchdog_with(wedged, queue, counters.clone(), Shutdown::new()).await;
    assert_eq!(fired, WatchdogFired::RecvqBacklog);
    assert!(counters.lock().await.tx_video_stalled);

    let recovered = FakeSignals::new(
        vec![Some(DEEP_QUEUE), Some(64 * 1024), Some(0)],
        ramp(0, 40_000, 20),
        10,
    );
    let after = run_until_spent(recovered, counters.clone()).await;

    assert_eq!(after, WatchdogFired::Cancelled);
    let c = *counters.lock().await;
    assert!(
        !c.tx_video_stalled,
        "the recovered link must clear the flag"
    );
    assert!(!c.tx_video_backpressured);
    assert_eq!(c.tx_video_recvq_bytes, 0);
    assert_eq!(
        c.tx_video_stall_kills, 1,
        "the kill count is cumulative churn, not per-watchdog state"
    );
}

#[tokio::test]
async fn the_production_signals_wait_for_real() {
    // The seam must not have turned the production poll into a hot spin.
    let signals = ProcSignals {
        stats: Arc::new(TxPlaneCounters::default()),
    };
    let before = signals.now();
    signals.wait(Duration::from_millis(5)).await;
    assert!(signals.now().saturating_duration_since(before) >= Duration::from_millis(5));
}
