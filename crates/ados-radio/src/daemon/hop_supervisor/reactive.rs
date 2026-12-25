//! When the link is bad because of the channel, which is what a hop can cure.
//!
//! Loss with a strong signal is interference. Loss with a weak one is range:
//! the next channel is as far away, and a hop costs a scan, an announce and a
//! respawn of a link that has nothing to spare. One bad interval is neither.

use std::time::{Duration, Instant};

use ados_link_model::link_quality::LinkStats;

/// Interfered intervals in a row that make a hop due.
const SAMPLES: u32 = 3;
/// Oldest interval that says anything about the channel now; also the longest
/// gap between two that still count as in a row.
const MAX_AGE: Duration = Duration::from_secs(3);

/// Counts the decoded uplink intervals that show interference.
#[derive(Debug)]
pub(super) struct InterferenceWatch {
    loss_threshold_percent: f64,
    /// The signal at or above which loss is not a matter of range.
    rssi_threshold_dbm: f64,
    /// When the last interval counted here was measured.
    last: Option<Instant>,
    streak: u32,
}

impl InterferenceWatch {
    pub(super) fn new(loss_threshold_percent: f64, rssi_threshold_dbm: f64) -> Self {
        Self {
            loss_threshold_percent,
            rssi_threshold_dbm,
            last: None,
            streak: 0,
        }
    }

    /// Take in the link block. Returns whether it holds an interval decoded
    /// since the last call: a block is held across intervals that decoded
    /// nothing, and one interval counts once.
    pub(super) fn observe(&mut self, link: &LinkStats, now: Instant) -> bool {
        let Some(at) = link.measured_at.filter(|_| link.is_measured()) else {
            return false;
        };
        if self.last == Some(at) || now.saturating_duration_since(at) > MAX_AGE {
            return false;
        }
        let in_a_row = self
            .last
            .is_some_and(|last| at.saturating_duration_since(last) <= MAX_AGE);
        self.last = Some(at);
        let interfered = link.loss_percent > self.loss_threshold_percent
            && link.rssi_dbm >= self.rssi_threshold_dbm;
        self.streak = match (interfered, in_a_row) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => self.streak.saturating_add(1),
        };
        true
    }

    /// Whether the channel has been interfered with for [`SAMPLES`] intervals
    /// in a row, up to now.
    pub(super) fn hop_due(&self, now: Instant) -> bool {
        self.streak >= SAMPLES
            && self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) <= MAX_AGE)
    }

    /// Start counting again: the samples so far are about another channel, or
    /// about one that was just judged.
    pub(super) fn clear(&mut self) {
        self.streak = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch() -> InterferenceWatch {
        InterferenceWatch::new(10.0, -75.0)
    }

    fn sample(at: Instant, loss_percent: f64, rssi_dbm: f64) -> LinkStats {
        LinkStats {
            packets_received: 500,
            loss_percent,
            rssi_dbm,
            measured_at: Some(at),
            ..LinkStats::default()
        }
    }

    /// Feed one sample a second from `t0`; returns the instant of the last.
    fn feed(w: &mut InterferenceWatch, t0: Instant, samples: &[(f64, f64)]) -> Instant {
        let mut at = t0;
        for (i, &(loss, rssi)) in samples.iter().enumerate() {
            at = t0 + Duration::from_secs(i as u64);
            assert!(w.observe(&sample(at, loss, rssi), at));
        }
        at
    }

    #[test]
    fn three_strong_and_lossy_samples_make_a_hop_due() {
        let t0 = Instant::now();
        let mut w = watch();
        let at = feed(&mut w, t0, &[(20.0, -50.0), (20.0, -50.0)]);
        assert!(!w.hop_due(at));
        let at = at + Duration::from_secs(1);
        w.observe(&sample(at, 20.0, -50.0), at);
        assert!(w.hop_due(at));
        w.clear();
        assert!(!w.hop_due(at));
    }

    #[test]
    fn loss_on_a_weak_signal_is_range_and_never_hops() {
        let mut w = watch();
        let at = feed(&mut w, Instant::now(), &[(60.0, -84.0); 10]);
        assert!(!w.hop_due(at));
    }

    #[test]
    fn a_weak_signal_without_loss_never_hops() {
        let mut w = watch();
        let at = feed(&mut w, Instant::now(), &[(0.0, -84.0); 10]);
        assert!(!w.hop_due(at));
    }

    #[test]
    fn a_clean_sample_starts_the_count_again() {
        let mut w = watch();
        let bad = (20.0, -50.0);
        let at = feed(&mut w, Instant::now(), &[bad, bad, (1.0, -50.0), bad, bad]);
        assert!(!w.hop_due(at));
    }

    #[test]
    fn one_interval_counts_once_and_a_held_one_goes_stale() {
        let t0 = Instant::now();
        let mut w = watch();
        let held = sample(t0, 40.0, -50.0);
        assert!(w.observe(&held, t0));
        for s in 1..10 {
            assert!(!w.observe(&held, t0 + Duration::from_secs(s)));
        }
        // Two more, but the first is too long ago to be in a row with them.
        let later = t0 + Duration::from_secs(9);
        let at = feed(&mut w, later, &[(40.0, -50.0); 2]);
        assert!(!w.hop_due(at));
        // A full streak is not evidence about now once it is old.
        let at = at + Duration::from_secs(1);
        w.observe(&sample(at, 40.0, -50.0), at);
        assert!(w.hop_due(at));
        assert!(!w.hop_due(at + Duration::from_secs(4)));
    }

    #[test]
    fn a_link_that_decoded_nothing_is_no_sample() {
        let mut w = watch();
        assert!(!w.observe(&LinkStats::default(), Instant::now()));
    }
}
