//! ADOS time for code that holds `Instant`s, and the Unix time of ADOS time 0.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ados_protocol::simclock::Clock;

/// ADOS time handed out as `Instant`s, for state machines (a neighbour table,
/// a freshness gate) written against `Instant`: the real `Instant::now()` on
/// wall, a fixed anchor plus the sim time on sim. Instants from
/// [`InstantClock::now`] are only compared with each other.
#[derive(Clone)]
pub struct InstantClock {
    clock: Clock,
    /// The `Instant` sim time 0 maps to.
    anchor: Instant,
}

impl InstantClock {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            anchor: Instant::now(),
        }
    }

    /// Wall time.
    pub fn wall() -> Self {
        Self::new(Clock::wall())
    }

    /// The clock the instants come from, for its timers
    /// ([`Clock::interval`], [`Clock::sleep`]).
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// ADOS time now. On sim it stands still while the simulator is paused or
    /// its feed is stale, and reads the anchor before the first tick.
    pub fn now(&self) -> Instant {
        match &self.clock {
            Clock::Wall(_) => Instant::now(),
            Clock::Sim(_) => self.anchor + Duration::from_nanos(self.clock.now_ns()),
        }
    }
}

impl std::fmt::Debug for InstantClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstantClock")
            .field("source", &self.clock.source())
            .finish()
    }
}

/// The Unix time, ms, at ADOS time 0 on `clock`: what a published absolute
/// time adds to an ADOS time. Read once, when the clock first has a time,
/// and kept: on wall it is when the clock was made; on sim it is the run's
/// epoch, so a published time advances with sim time at the simulator's
/// speed. `None` on sim before the first tick.
pub fn unix_epoch_ms(clock: &Clock) -> Option<u64> {
    if matches!(clock, Clock::Sim(_)) && clock.sim_ns().is_none() {
        return None;
    }
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Some(unix_ms.saturating_sub(clock.now_ms()))
}
