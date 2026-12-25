//! The systemd watchdog keep-alive, coupled to the writer.

use super::*;

/// The watchdog keep-alive loop, coupled to the writer's progress stamp.
///
/// Runs until aborted: on each tick it feeds the watchdog ONLY while the
/// writer is still stamping. A writer that wedged inside a commit, or one
/// whose loop returned, stops the pings, so `WatchdogSec` expires and systemd
/// restarts the unit instead of leaving an `active (running)` daemon in front
/// of a store that is recording nothing.
///
/// Generic over the ping so the coupling is testable without systemd; the
/// supervisor's watchdog is built the same way for the same reason.
pub(crate) async fn watchdog_loop<F>(
    interval: Duration,
    budget: Duration,
    health: WriterHealth,
    mut ping: F,
) where
    F: FnMut(),
{
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first tick fires immediately; skip pinging on it so the cadence
    // stays a steady `interval`.
    tick.tick().await;
    let mut withheld = false;
    loop {
        tick.tick().await;
        if health.is_alive(budget) {
            if withheld {
                withheld = false;
                tracing::warn!("writer resumed; feeding the watchdog again");
            }
            ping();
        } else if !withheld {
            withheld = true;
            // One line per stall entry, not one per tick: systemd is about to
            // restart the unit and this is the only in-process record of why.
            tracing::error!(
                since_mark_s = health.since_mark().as_secs(),
                budget_s = budget.as_secs(),
                "writer stopped making progress; withholding the systemd watchdog"
            );
        }
    }
}
