//! A systemd watchdog fed by one loop's progress.
//!
//! Liveness of such a service is not "the process exists" and not "the tokio
//! runtime still schedules tasks": a wedged pass satisfies both while the work
//! the unit exists for has stopped. So the ticker pings only while
//! [`MonitorProgress`] keeps advancing; when it stalls past the budget the pings
//! stop, `WatchdogSec` expires and systemd restarts the unit.
//!
//! The loop stamps progress at every stage boundary, not just at the end of a
//! pass, so a slow but advancing pass keeps the watchdog fed while a pass stuck
//! inside one stage does not. Each external command a stage runs must be bounded
//! on its own, so a stall is a real wedge (a deadlock, a blocked-forever
//! syscall) rather than a slow command.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

/// `WatchdogSec=` of the units fed this way: the supervisor and the ground
/// receive planes. The keep-alive ticker pings at a fraction of this so a single
/// ping miss still leaves margin before systemd's SIGKILL deadline. Kept in
/// lock-step with their files in `data/systemd/`.
pub const WATCHDOG_SEC: u64 = 30;

/// How far behind the monitor pass may fall before the watchdog stops being
/// fed, expressed as a multiple of the monitor interval plus a fixed grace.
/// Three intervals tolerates two skipped ticks; the 60 s grace covers the
/// longest legitimate single stage (a service stop ceiling plus a USB rebind),
/// each of whose subprocesses is itself bounded.
const STALL_INTERVAL_MULTIPLE: u32 = 3;
const STALL_GRACE: Duration = Duration::from_secs(60);

/// The cadence the keep-alive ticker pings at: `WatchdogSec / 3`, floored at
/// 1 s. A third of the deadline tolerates two consecutive missed pings before
/// systemd would act, which is the conventional safe margin. Pulled out as a
/// pure function so the cadence is unit-testable without the runtime.
pub fn watchdog_interval(watchdog_sec: u64) -> Duration {
    Duration::from_secs((watchdog_sec / 3).max(1))
}

/// The stall budget for a monitor interval: how long the pass may go without
/// stamping progress before the watchdog stops being fed. Pure so the budget is
/// testable and so the one arithmetic lives in one place.
pub fn stall_budget(monitor_interval: Duration) -> Duration {
    monitor_interval * STALL_INTERVAL_MULTIPLE + STALL_GRACE
}

/// Shared progress marker.
///
/// The working loop stamps this as it advances through a pass; the watchdog
/// ticker reads it and refuses to ping when it stops moving. Cheap enough to stamp at every
/// stage boundary (one relaxed atomic store) and lock-free, so it can never
/// itself be the thing that blocks the pass.
///
/// Uses `tokio::time::Instant` so a paused-clock test drives it deterministically.
#[derive(Clone, Debug)]
pub struct MonitorProgress {
    epoch: Instant,
    /// Milliseconds since `epoch` at the last stamp.
    last_ms: Arc<AtomicU64>,
}

impl MonitorProgress {
    /// Start marked as fresh, so the ticker feeds the watchdog from boot
    /// through the first pass.
    pub fn new() -> Self {
        MonitorProgress {
            epoch: Instant::now(),
            last_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Stamp progress. Called at every monitor-pass stage boundary.
    pub fn mark(&self) {
        let ms = Instant::now().duration_since(self.epoch).as_millis() as u64;
        self.last_ms.store(ms, Ordering::Relaxed);
    }

    /// How long since the last stamp.
    pub fn since_mark(&self) -> Duration {
        let now_ms = Instant::now().duration_since(self.epoch).as_millis() as u64;
        Duration::from_millis(now_ms.saturating_sub(self.last_ms.load(Ordering::Relaxed)))
    }
}

impl Default for MonitorProgress {
    fn default() -> Self {
        Self::new()
    }
}

/// The watchdog keep-alive loop, with the ping action injected.
///
/// Runs forever: on each tick it feeds the watchdog only while the monitor pass
/// is still advancing. Compiled on every host and generic over the ping so the
/// coupling is testable without systemd.
pub async fn watchdog_loop<F>(
    interval: Duration,
    budget: Duration,
    progress: MonitorProgress,
    mut ping: F,
) where
    F: FnMut(),
{
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut stalled = false;
    loop {
        tick.tick().await;
        let since = progress.since_mark();
        if since > budget {
            if !stalled {
                stalled = true;
                // One line per stall entry, not one per tick: the unit is about
                // to be restarted by systemd and this is the only in-process
                // record of why.
                tracing::error!(
                    stalled_for_s = since.as_secs(),
                    budget_s = budget.as_secs(),
                    "monitor_pass_stalled_withholding_watchdog"
                );
            }
            continue;
        }
        if stalled {
            stalled = false;
            tracing::warn!(
                since_mark_s = since.as_secs(),
                "monitor_pass_resumed_feeding_watchdog"
            );
        }
        ping();
    }
}

/// Spawn the watchdog keep-alive ticker, coupled to `progress`.
#[cfg(target_os = "linux")]
pub fn spawn_watchdog_pinger(progress: MonitorProgress, monitor_interval: Duration) {
    let interval = watchdog_interval(WATCHDOG_SEC);
    let budget = stall_budget(monitor_interval);
    tokio::spawn(async move {
        watchdog_loop(interval, budget, progress, crate::notify::watchdog).await
    });
}

/// Off Linux there is no systemd watchdog to feed; the ticker is a no-op so the
/// startup path stays identical.
#[cfg(not(target_os = "linux"))]
pub fn spawn_watchdog_pinger(_progress: MonitorProgress, _monitor_interval: Duration) {}

#[cfg(test)]
mod tests;
