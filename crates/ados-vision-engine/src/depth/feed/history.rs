//! A few seconds of samples on the flight controller's own clock
//! (`time_boot_ms`), read back at the instant a frame was exposed.

use std::collections::VecDeque;

/// How far back the attitude history reaches, on the flight controller's
/// clock, ms. A detector batch is a few hundred ms behind its frame.
pub const ATTITUDE_HISTORY_MS: u64 = 4_000;

/// The longest gap between two attitude samples interpolated across, ms
/// (the stream runs at 10 Hz or faster); and the longest a frame may be
/// newer than the newest sample and still take it, ms.
const ATTITUDE_MAX_GAP_MS: f64 = 250.0;
pub(super) const ATTITUDE_MAX_HOLD_MS: f64 = 100.0;

/// When a frame was exposed, on one of the two clocks the history can read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameTime {
    /// The engine's monotonic clock, ms. The history maps it onto the flight
    /// controller's clock with the smallest arrival delay it has seen.
    Host(f64),
    /// The flight controller's own clock (`time_boot_ms`), ms: a simulated
    /// frame stamped with simulation time, when the flight controller runs
    /// on that clock too.
    FlightController(f64),
}

/// One sample of a history kept on the flight controller's clock.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sample<T> {
    /// `time_boot_ms`.
    pub(super) fc_ms: u64,
    /// Arrival on the engine's monotonic clock.
    pub(super) rx_ms: u64,
    pub(super) value: T,
}

/// Add a sample to a history. A repeated sample is skipped; one older than
/// the newest means the flight controller restarted, and the history starts
/// over. Samples older than [`ATTITUDE_HISTORY_MS`] before it are dropped.
pub(super) fn push_sample<T>(h: &mut VecDeque<Sample<T>>, s: Sample<T>) {
    match h.back() {
        Some(last) if last.fc_ms == s.fc_ms => return,
        Some(last) if last.fc_ms > s.fc_ms => h.clear(),
        _ => {}
    }
    let fc_ms = s.fc_ms;
    h.push_back(s);
    while h
        .front()
        .is_some_and(|x| x.fc_ms + ATTITUDE_HISTORY_MS < fc_ms)
    {
        h.pop_front();
    }
}

/// The two samples around the instant `at` and how far it lies from the
/// first to the second (`0..1`; the newest twice when `at` is just past
/// it). `None` when the history does not cover that instant: older than its
/// first sample, newer than its last by more than [`ATTITUDE_MAX_HOLD_MS`],
/// or inside a gap of more than [`ATTITUDE_MAX_GAP_MS`].
pub(super) fn locate<T: Copy>(s: &VecDeque<Sample<T>>, at: FrameTime) -> Option<(T, T, f32)> {
    let fc = match at {
        FrameTime::FlightController(ms) => ms,
        // The sample that arrived soonest after its stamp fixes the offset
        // between the clocks; later arrivals only queued.
        FrameTime::Host(ms) => {
            let offset = s
                .iter()
                .map(|x| x.rx_ms as f64 - x.fc_ms as f64)
                .min_by(f64::total_cmp)?;
            ms - offset
        }
    };
    let first = s.front()?;
    let last = s.back()?;
    if fc < first.fc_ms as f64 || fc > last.fc_ms as f64 + ATTITUDE_MAX_HOLD_MS {
        return None;
    }
    if fc >= last.fc_ms as f64 {
        return Some((last.value, last.value, 0.0));
    }
    let i = s.partition_point(|x| (x.fc_ms as f64) <= fc);
    let (a, b) = (s[i - 1], s[i]);
    let span = (b.fc_ms - a.fc_ms) as f64;
    if span > ATTITUDE_MAX_GAP_MS {
        return None;
    }
    Some((a.value, b.value, ((fc - a.fc_ms as f64) / span) as f32))
}
