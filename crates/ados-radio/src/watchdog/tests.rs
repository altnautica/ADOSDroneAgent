use super::*;
use crate::video_queue::VideoQueue;

mod recvq_loop;

/// Each control plane's own stats counter must advance inside the 30 s
/// window. A counter that keeps moving never fires; one that goes flat for
/// the whole window names its plane, whichever of the two it is.
#[test]
fn a_flat_control_plane_counter_fires_after_the_window() {
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);

    // Both advancing every 5 s poll: never fires.
    let mut live = ControlStallTracker::new(t0, (0, 0));
    for poll in 1..=20u64 {
        assert_eq!(live.observe(at(poll * 5), (poll, poll * 5)), None);
    }

    // The receiver stops printing stats at t=10: fires at t=40, not before.
    let mut rx = ControlStallTracker::new(t0, (0, 0));
    assert_eq!(rx.observe(at(5), (1, 5)), None);
    assert_eq!(rx.observe(at(10), (2, 10)), None);
    assert_eq!(rx.observe(at(35), (7, 10)), None);
    assert_eq!(rx.observe(at(40), (8, 10)), Some(ControlPlane::RxControl));

    // The transmitter stops printing while the receiver goes on.
    let mut tx = ControlStallTracker::new(t0, (0, 0));
    assert_eq!(tx.observe(at(10), (1, 10)), None);
    assert_eq!(tx.observe(at(30), (1, 30)), None);
    assert_eq!(tx.observe(at(40), (1, 40)), Some(ControlPlane::TxControl));
}

/// With no usable pair key nothing is sent on the control plane, so its ingress
/// stays flat for the whole flight while its loop turns: never a stall.
#[test]
fn a_control_transmitter_with_nothing_to_send_is_not_stalled() {
    let t0 = Instant::now();
    let seen = |s: u64| control_counters((totals(s, 0, 0), s));
    let mut idle = ControlStallTracker::new(t0, seen(0));
    for s in (5..=300u64).step_by(5) {
        assert_eq!(idle.observe(t0 + Duration::from_secs(s), seen(s)), None);
    }
}

/// A wanted aux pair whose process exited, or whose restart failed and
/// left it down, is restarted; only a closed stream is left alone.
#[test]
fn a_wanted_aux_pair_that_is_down_is_restarted() {
    assert_eq!(aux_pair_action(false, false, false), AuxPairAction::Idle);
    assert_eq!(aux_pair_action(true, true, false), AuxPairAction::Watch);
    assert_eq!(aux_pair_action(true, true, true), AuxPairAction::Restart);
    assert_eq!(aux_pair_action(true, false, false), AuxPairAction::Restart);
}

#[test]
fn tx_silence_threshold_is_30s() {
    assert_eq!(TX_SILENCE_THRESHOLD.as_secs(), 30);
}

#[test]
fn poll_intervals() {
    assert_eq!(POLL_INTERVAL.as_secs(), 5);
    // The bitrate controller ticks once a second and reads the backpressure
    // flag each time.
    assert_eq!(RECVQ_POLL_INTERVAL.as_secs(), 1);
}

#[test]
fn recvq_sustained_threshold_is_15s() {
    assert_eq!(RECVQ_SUSTAINED_THRESHOLD.as_secs(), 15);
}

#[test]
fn fresh_counters_are_zeroed() {
    let c = WatchdogCounters::default();
    assert_eq!(c.tx_zombie_kills, 0);
    assert_eq!(c.tx_video_stall_kills, 0);
    assert_eq!(c.tx_video_recvq_bytes, 0);
    assert!(!c.tx_video_stalled);
}

#[tokio::test]
async fn counter_handle_is_shareable_and_mutable() {
    let counters = new_counters();
    let clone = counters.clone();
    clone.lock().await.tx_zombie_kills += 1;
    clone.lock().await.tx_video_stalled = true;
    let c = *counters.lock().await;
    assert_eq!(c.tx_zombie_kills, 1);
    assert!(c.tx_video_stalled);
}

/// The kernel depth that counts as deep at the default rate.
fn backlog() -> u64 {
    VideoQueue::default().backlog_bytes()
}

#[test]
fn a_drained_queue_is_backpressure_not_a_wedge() {
    let deep = backlog() + 1;
    let tick = |q, draining| recvq_tick_decision(q, backlog(), draining, false);

    // Killing a transmitter that reads steadily drops the link and changes
    // nothing about the offered rate, so it must never be a wedge.
    assert_eq!(tick(deep, true), RecvqTick::Backpressured);
    // Same depth, no read progress: genuinely stuck, and a kill is the only
    // recovery.
    assert_eq!(tick(deep, false), RecvqTick::Wedged);
    // At or below the threshold nothing fires, draining or not.
    for q in [0, backlog()] {
        assert_eq!(tick(q, false), RecvqTick::Clear);
        assert_eq!(tick(q, true), RecvqTick::Clear);
    }
}

#[test]
fn a_transmitter_dropping_what_it_reads_is_backpressured_on_a_shallow_queue() {
    let tick = |draining| recvq_tick_decision(0, backlog(), draining, true);
    assert_eq!(tick(true), RecvqTick::Backpressured);
    // An old verdict on a transmitter that has stopped reading says nothing.
    assert_eq!(tick(false), RecvqTick::Clear);
}

#[test]
fn aux_idle_stream_is_never_restarted_but_post_activity_stall_is() {
    // A freshly-opened stream that has never fed: the counter is flat and
    // there has been no prior activity. Even after the silence window has
    // elapsed, an idle stream must be HELD (left running), never restarted.
    assert_eq!(
        aux_tick_decision(100, 100, false, true),
        AuxTick::Hold,
        "an idle stream past the window must not be restarted"
    );
    // The same flat counter within the window is also a Hold.
    assert_eq!(aux_tick_decision(100, 100, false, false), AuxTick::Hold);

    // The plugin fed the pipe: the counter advanced → Progress (resets the
    // clock, marks activity).
    assert_eq!(aux_tick_decision(100, 140, false, false), AuxTick::Progress);
    assert_eq!(aux_tick_decision(100, 140, true, true), AuxTick::Progress);

    // After prior activity the counter goes flat: within the window it Holds,
    // but once the silence window elapses it is a genuine stall → Restart.
    assert_eq!(aux_tick_decision(140, 140, true, false), AuxTick::Hold);
    assert_eq!(
        aux_tick_decision(140, 140, true, true),
        AuxTick::Restart,
        "a fed-then-silent stream past the window is a real stall"
    );
}

#[test]
fn aux_thresholds_match_the_data_plane_contract() {
    // The aux liveness watchdog reuses the same 5 s poll / 30 s silence window
    // as the data-plane TX watchdog, so a stalled aux transmitter is recovered
    // on the same cadence the operator already expects.
    assert_eq!(AUX_POLL_INTERVAL.as_secs(), 5);
    assert_eq!(AUX_SILENCE_THRESHOLD.as_secs(), 30);
}

fn totals(lines: u64, bytes_in: u64, bytes_injected: u64) -> TxPlaneTotals {
    TxPlaneTotals {
        lines,
        bytes_in,
        bytes_injected,
        ..TxPlaneTotals::default()
    }
}

/// The data plane is judged from its own stats totals: injection keeps it
/// healthy, ingress with no injection is a stall, a loop that stops printing
/// is a stall, and no ingress at all is an idle encoder that is never killed.
#[test]
fn the_data_plane_is_judged_from_its_own_stats_totals() {
    let t0 = tokio::time::Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let window = TX_SILENCE_THRESHOLD;

    let mut healthy = TxPlaneTracker::new(t0, totals(0, 0, 0), window);
    for poll in 1..=12u64 {
        let v = healthy.observe(at(poll * 5), totals(poll * 5, poll * 1000, poll * 1100));
        assert!(!v.is_some_and(|v| v.is_stall()), "poll {poll}: {v:?}");
    }

    let mut not_injecting = TxPlaneTracker::new(t0, totals(0, 0, 0), window);
    let mut verdict = None;
    for poll in 1..=6u64 {
        verdict = not_injecting.observe(at(poll * 5), totals(poll * 5, poll * 1000, 0));
    }
    assert_eq!(verdict, Some(TxVerdict::StalledNotInjecting));

    let mut silent = TxPlaneTracker::new(t0, totals(0, 0, 0), window);
    assert_eq!(silent.observe(at(5), totals(5, 500, 550)), None);
    assert_eq!(
        silent.observe(at(35), totals(5, 500, 550)),
        Some(TxVerdict::StalledSilent)
    );

    let mut idle = TxPlaneTracker::new(t0, totals(0, 0, 0), window);
    let mut verdict = None;
    for poll in 1..=6u64 {
        verdict = idle.observe(at(poll * 5), totals(poll * 5, 0, 0));
    }
    assert_eq!(verdict, Some(TxVerdict::Idle));
}

#[tokio::test]
async fn tx_health_watchdog_cancels_promptly() {
    let counters = new_counters();
    let cancel = Shutdown::new();
    cancel.trigger();
    let backend: crate::backend::DynBackend = Arc::new(crate::backend::KernelMonitorBackend::new(
        ados_link_model::config::WfbConfig::default(),
    ));
    let fired = tx_health_watchdog(
        &backend,
        "ados-test-nonexistent-iface",
        Arc::new(TxPlaneCounters::default()),
        counters,
        cancel,
    )
    .await;
    assert_eq!(fired, WatchdogFired::Cancelled);
}
