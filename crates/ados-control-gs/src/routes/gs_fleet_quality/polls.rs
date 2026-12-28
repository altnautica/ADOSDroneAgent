//! How a drone's last few status polls went.

use std::time::{Duration, Instant};

/// How many polls are kept. They are a second apart, more while answers are
/// missing.
const KEPT: usize = 5;

/// One poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Poll {
    sent: Instant,
    /// How long the answer took; `None` when none came in time.
    round_trip: Option<Duration>,
}

/// The last [`KEPT`] polls of one drone. Every question about them is about those
/// sent at `from` or later; `None` asks about all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Polls {
    last: [Option<Poll>; KEPT],
    /// Where the next one goes, over the oldest.
    next: usize,
}

impl Polls {
    pub fn answered(&mut self, sent: Instant, round_trip: Duration) {
        self.push(sent, Some(round_trip));
    }

    pub fn lost(&mut self, sent: Instant) {
        self.push(sent, None);
    }

    fn push(&mut self, sent: Instant, round_trip: Option<Duration>) {
        self.last[self.next] = Some(Poll { sent, round_trip });
        self.next = (self.next + 1) % KEPT;
    }

    fn since(&self, from: Option<Instant>) -> impl Iterator<Item = &Poll> {
        let polls = self.last.iter().flatten();
        polls.filter(move |poll| from.is_none_or(|from| poll.sent >= from))
    }

    /// Whether one of them got no answer in time.
    pub fn any_lost(&self, from: Option<Instant>) -> bool {
        self.since(from).any(|poll| poll.round_trip.is_none())
    }

    /// The median round trip of those answered; `None` without one.
    pub fn round_trip(&self, from: Option<Instant>) -> Option<Duration> {
        let mut trips: Vec<Duration> = self.since(from).filter_map(|p| p.round_trip).collect();
        trips.sort_unstable();
        trips.get(trips.len() / 2).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_five_polls_count_and_only_those_sent_since() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut polls = Polls::default();
        assert_eq!(
            (polls.any_lost(None), polls.round_trip(None)),
            (false, None)
        );
        polls.lost(at(0));
        assert_eq!((polls.any_lost(None), polls.round_trip(None)), (true, None));
        // One slow answer does not move the median.
        for (s, ms) in [(1, 20), (2, 900), (3, 30), (4, 10)] {
            polls.answered(at(s), Duration::from_millis(ms));
        }
        assert!(polls.any_lost(None) && !polls.any_lost(Some(at(1))));
        let last = polls.round_trip(Some(at(4)));
        assert_eq!(last, Some(Duration::from_millis(10)));
        assert_eq!(polls.round_trip(Some(at(5))), None);
        polls.answered(at(5), Duration::from_millis(40));
        assert!(!polls.any_lost(None));
        assert_eq!(polls.round_trip(None), Some(Duration::from_millis(30)));
    }
}
