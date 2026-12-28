//! Readings of a running total, a second apart, and the change across the last
//! two seconds of them.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The span a figure is measured over.
const SPAN: Duration = Duration::from_secs(2);
/// A reading a little under [`SPAN`] old still counts: ticks are not exact.
const MIN_SPAN: Duration = Duration::from_millis(1500);
/// A reading older than this says nothing about the last two seconds.
const MAX_SPAN: Duration = Duration::from_secs(5);

/// The recent readings of one running total.
#[derive(Debug)]
pub struct Window<T> {
    readings: VecDeque<(Instant, T)>,
}

impl<T> Default for Window<T> {
    fn default() -> Self {
        Self {
            readings: VecDeque::new(),
        }
    }
}

impl<T: Copy> Window<T> {
    /// Add the reading taken at `at`, dropping those no figure needs again.
    pub fn push(&mut self, at: Instant, value: T) {
        self.readings.push_back((at, value));
        while self
            .readings
            .get(1)
            .is_some_and(|(next, _)| at.duration_since(*next) >= SPAN)
        {
            self.readings.pop_front();
        }
        while self
            .readings
            .front()
            .is_some_and(|(first, _)| at.duration_since(*first) > MAX_SPAN)
        {
            self.readings.pop_front();
        }
    }

    /// The readings the current figure is taken between and the time from one
    /// to the other; `None` until they span the window.
    pub fn span(&self) -> Option<(T, T, Duration)> {
        let (first_at, first) = *self.readings.front()?;
        let (last_at, last) = *self.readings.back()?;
        let elapsed = last_at.duration_since(first_at);
        (elapsed >= MIN_SPAN).then_some((first, last, elapsed))
    }

    pub fn clear(&mut self) {
        self.readings.clear();
    }
}

impl Window<u64> {
    /// How much the total grew per second; `None` until two readings span the
    /// window, and after a total that went down (its source restarted).
    pub fn per_second(&self) -> Option<f64> {
        let (first, last, elapsed) = self.span()?;
        Some(last.checked_sub(first)? as f64 / elapsed.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_needs_two_seconds_of_readings_and_uses_only_the_last_two() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = Window::default();
        w.push(at(0), 1_000_000);
        assert_eq!(w.per_second(), None, "a lifetime total is not a rate");
        w.push(at(1), 1_000_100);
        assert_eq!(w.per_second(), None);
        w.push(at(2), 1_000_200);
        assert_eq!(w.per_second(), Some(100.0));
        // The first second was quiet: it leaves the window.
        w.push(at(3), 1_002_100);
        w.push(at(4), 1_004_200);
        assert_eq!(w.per_second(), Some(2000.0));
    }

    #[test]
    fn a_total_that_went_down_has_no_rate_until_the_window_is_past_it() {
        let t0 = Instant::now();
        let mut w = Window::default();
        for (s, total) in [(0, 500), (1, 600), (2, 10)] {
            w.push(t0 + Duration::from_secs(s), total);
        }
        assert_eq!(w.per_second(), None);
        w.push(t0 + Duration::from_secs(3), 20);
        assert_eq!(w.per_second(), None);
        w.push(t0 + Duration::from_secs(4), 30);
        assert_eq!(w.per_second(), Some(10.0));
    }

    #[test]
    fn a_reading_from_before_a_stall_is_dropped() {
        let t0 = Instant::now();
        let mut w = Window::default();
        w.push(t0, 0u64);
        w.push(t0 + Duration::from_secs(60), 6000);
        assert_eq!(w.per_second(), None);
    }
}
