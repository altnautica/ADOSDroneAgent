//! Which of its two links carries a drone: the one rule every process of a
//! ground station follows.
//!
//! A drone can be heard over the station's hotspot (Wi-Fi) and over the
//! long-range radio at once. Its telemetry and the station's heartbeat use both
//! links all the time; everything else takes one, and [`LinkChoice`] says which.
//! Three processes ask it for each drone:
//!
//! * the control front, whose answer is the `bearer` in the `fleet-members`
//!   document and moves video, boxes and requests;
//! * the MAVLink router and the pilot relay, for commands and sticks. They
//!   leave a silent Wi-Fi link on what they hear themselves, without waiting
//!   for the document, and go back only while the document says Wi-Fi.
//!
//! What counts as hearing a drone on Wi-Fi is any message from it on that link,
//! not only a MAVLink HEARTBEAT, which comes once a second and could never show
//! a loss within [`WIFI_LOST_AFTER`]. Telemetry runs far above twice a second,
//! and a link that says nothing for [`WIFI_ASK_AFTER`] is pinged, so silence
//! means that the link is gone and not that the drone had nothing to say.
//!
//! Leaving a link that carries nothing is never delayed. Every other move waits
//! for [`BETWEEN_MOVES`] after the one before, and the return to Wi-Fi for
//! [`CLEAN_BEFORE_RETURN`] without a loss. A link that keeps failing therefore
//! costs at most one return in that time.
//!
//! The clock is passed in.

use std::time::{Duration, Instant};

use crate::fleet_members::Bearer;

/// A Wi-Fi link that delivered nothing for this long is lost.
pub const WIFI_LOST_AFTER: Duration = Duration::from_millis(500);
/// A Wi-Fi link silent for this long is pinged, and nothing that could arrive
/// late is written to it until it answers.
pub const WIFI_ASK_AFTER: Duration = Duration::from_millis(200);
/// A drone is heard on the radio while something came from it within this: two
/// of its once-a-second heartbeats may be lost on the air.
pub const RADIO_HEARD_FOR: Duration = Duration::from_secs(3);
/// Wi-Fi carries a drone again after this long without a loss.
pub const CLEAN_BEFORE_RETURN: Duration = Duration::from_secs(10);
/// The least time between two moves of one drone, except off a lost link.
pub const BETWEEN_MOVES: Duration = Duration::from_secs(20);

/// When a drone was heard on one Wi-Fi link.
#[derive(Debug, Clone, Copy, Default)]
pub struct Heard {
    last: Option<Instant>,
    clean_since: Option<Instant>,
}

impl Heard {
    /// Something came from the drone at `now`.
    pub fn note(&mut self, now: Instant) {
        if !self.up(now) {
            self.clean_since = Some(now);
        }
        self.last = Some(now);
    }

    /// How long nothing has come; `None` when nothing ever did.
    pub fn silence(&self, now: Instant) -> Option<Duration> {
        self.last.map(|at| now.saturating_duration_since(at))
    }

    /// Whether the link carries the drone's traffic.
    pub fn up(&self, now: Instant) -> bool {
        self.silence(now).is_some_and(|s| s < WIFI_LOST_AFTER)
    }

    /// Whether the link answers without being waited for.
    pub fn prompt(&self, now: Instant) -> bool {
        self.silence(now).is_some_and(|s| s < WIFI_ASK_AFTER)
    }

    /// How long it has been up without a loss, to the last word from the drone:
    /// a silence that may turn into a loss adds nothing. Zero while it is lost.
    pub fn clean(&self, now: Instant) -> Duration {
        match (self.clean_since, self.last) {
            (Some(since), Some(last)) if self.up(now) => last.saturating_duration_since(since),
            _ => Duration::ZERO,
        }
    }
}

/// How a drone is heard at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sight {
    pub wifi: bool,
    /// How long Wi-Fi has been up without a loss.
    pub wifi_clean: Duration,
    pub radio: bool,
}

impl Sight {
    /// A drone heard on `wifi` as noted, and on the radio or not.
    pub fn of(wifi: &Heard, radio: bool, now: Instant) -> Self {
        Self {
            wifi: wifi.up(now),
            wifi_clean: wifi.clean(now),
            radio,
        }
    }
}

/// Why a drone changed link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The first link it was heard on.
    Found,
    WifiLost,
    RadioLost,
    /// Another decision put it on the radio.
    Asked,
    /// Wi-Fi has been clean for long enough.
    WifiBack,
}

/// The link that carries one drone. [`Bearer::None`] until it is heard.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkChoice {
    carrier: Bearer,
    moved: Option<Instant>,
}

impl LinkChoice {
    /// A choice taken over from another process that has carried the drone on
    /// `carrier` until `now`. How long ago it moved is not known, so the spacing
    /// starts over.
    pub fn taken_over(carrier: Bearer, now: Instant) -> Self {
        Self {
            carrier,
            moved: (carrier != Bearer::None).then_some(now),
        }
    }

    pub fn carrier(&self) -> Bearer {
        self.carrier
    }

    /// How long ago it last moved; `None` when it never did.
    pub fn since_move(&self, now: Instant) -> Option<Duration> {
        self.moved.map(|at| now.saturating_duration_since(at))
    }

    /// Whether the last move is long enough ago for one that is a choice.
    pub fn rested(&self, now: Instant) -> bool {
        self.since_move(now).is_none_or(|ago| ago >= BETWEEN_MOVES)
    }

    /// Settle the link at `now`. `wanted` is the link a slower decision asks
    /// for, `None` while there is no such decision: the drone then stays on the
    /// link that works. Answers why it moved, if it did.
    ///
    /// A drone heard on neither link stays where it is: there is nothing to
    /// move to, and the first link to carry it again is the better guess.
    pub fn decide(&mut self, now: Instant, seen: Sight, wanted: Option<Bearer>) -> Option<Why> {
        let (to, why) = match self.carrier {
            Bearer::None if seen.wifi => (Bearer::Wifi, Why::Found),
            Bearer::None if seen.radio => (Bearer::Rtl, Why::Found),
            Bearer::Wifi if seen.radio && !seen.wifi => (Bearer::Rtl, Why::WifiLost),
            Bearer::Wifi if seen.radio && wanted == Some(Bearer::Rtl) => (Bearer::Rtl, Why::Asked),
            Bearer::Rtl if seen.wifi && !seen.radio => (Bearer::Wifi, Why::RadioLost),
            Bearer::Rtl
                if wanted == Some(Bearer::Wifi)
                    && seen.wifi
                    && seen.wifi_clean >= CLEAN_BEFORE_RETURN
                    && self.rested(now) =>
            {
                (Bearer::Wifi, Why::WifiBack)
            }
            _ => return None,
        };
        // Finding a drone is not a move: nothing was carried before it.
        if why != Why::Found {
            self.moved = Some(now);
        }
        self.carrier = to;
        Some(why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One drone whose Wi-Fi delivers something every 100 ms while `wifi` is on,
    /// with a clock the test moves.
    struct Bench {
        start: Instant,
        ms: u64,
        heard: Heard,
        choice: LinkChoice,
        wifi: bool,
        radio: bool,
        wanted: Option<Bearer>,
        moves: Vec<(u64, Bearer, Why)>,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                ms: 0,
                heard: Heard::default(),
                choice: LinkChoice::default(),
                wifi: true,
                radio: true,
                wanted: Some(Bearer::Wifi),
                moves: Vec::new(),
            }
        }

        fn run(&mut self, ms: u64) {
            for _ in 0..ms / 100 {
                let now = self.start + Duration::from_millis(self.ms);
                if self.wifi {
                    self.heard.note(now);
                }
                let seen = Sight::of(&self.heard, self.radio, now);
                if let Some(why) = self.choice.decide(now, seen, self.wanted) {
                    self.moves.push((self.ms, self.choice.carrier(), why));
                }
                self.ms += 100;
            }
        }

        /// The moves since the last call.
        fn moves(&mut self) -> Vec<(u64, Bearer, Why)> {
            std::mem::take(&mut self.moves)
        }
    }

    use Bearer::{Rtl, Wifi};

    #[test]
    fn a_lost_wifi_link_is_left_at_half_a_second_and_not_before() {
        let mut b = Bench::new();
        b.run(1000);
        assert_eq!(b.moves(), [(0, Wifi, Why::Found)]);
        b.wifi = false;
        // Last heard at 900 ms.
        b.run(400);
        assert_eq!(b.moves(), []);
        b.run(100);
        assert_eq!(b.moves(), [(1400, Rtl, Why::WifiLost)]);
    }

    #[test]
    fn with_no_radio_heard_the_drone_stays_and_moves_when_one_is() {
        let mut b = Bench::new();
        b.radio = false;
        b.run(1000);
        b.moves();
        b.wifi = false;
        b.run(60_000);
        assert_eq!((b.moves(), b.choice.carrier()), (vec![], Wifi));
        b.radio = true;
        b.run(100);
        assert_eq!(b.moves(), [(61_000, Rtl, Why::WifiLost)]);
    }

    #[test]
    fn the_return_waits_for_ten_clean_seconds_and_twenty_since_the_move() {
        let mut b = Bench::new();
        b.run(1000);
        b.wifi = false;
        b.run(1000);
        b.moves();
        // Off at 1.4 s, back at 2 s: the spacing is the longer wait.
        b.wifi = true;
        b.run(60_000);
        assert_eq!(b.moves(), [(21_400, Wifi, Why::WifiBack)]);

        // Off for longer than the spacing: ten clean seconds are.
        b.wifi = false;
        b.run(38_000);
        b.moves();
        b.wifi = true;
        b.run(20_000);
        assert_eq!(b.moves(), [(110_000, Wifi, Why::WifiBack)]);
    }

    #[test]
    fn one_short_loss_starts_the_ten_seconds_again() {
        let mut b = Bench::new();
        b.run(1000);
        b.wifi = false;
        b.run(30_000);
        b.moves();
        b.wifi = true;
        b.run(9_900);
        b.wifi = false;
        b.run(500);
        b.wifi = true;
        b.run(9_900);
        assert_eq!(b.moves(), []);
        b.run(200);
        assert_eq!(b.moves().len(), 1);
    }

    /// Whatever the pattern, a return is at least the spacing after the move
    /// before it, so there is at most one round trip in that time.
    #[test]
    fn a_flapping_link_returns_at_most_once_in_twenty_seconds() {
        // Drops every eight seconds: never clean for long enough.
        let mut b = Bench::new();
        for _ in 0..40 {
            b.wifi = true;
            b.run(8_000);
            b.wifi = false;
            b.run(1_000);
        }
        let moves = b.moves();
        assert_eq!(moves.len(), 2, "found, then one move and no return");

        for (up, down) in [(11_000, 700), (12_000, 3_000), (15_000, 600), (25_000, 900)] {
            let mut b = Bench::new();
            for _ in 0..40 {
                b.wifi = true;
                b.run(up);
                b.wifi = false;
                b.run(down);
            }
            let moves = b.moves();
            assert!(moves.len() > 3);
            for pair in moves.windows(2) {
                if pair[1].1 == Wifi {
                    assert!(pair[1].0 - pair[0].0 >= 20_000, "{up}/{down}: {pair:?}");
                }
            }
            let returns: Vec<u64> = moves.iter().filter(|m| m.1 == Wifi).map(|m| m.0).collect();
            assert!(returns.windows(2).all(|r| r[1] - r[0] >= 20_000));
        }
    }

    #[test]
    fn without_a_slower_decision_the_drone_stays_on_the_link_that_works() {
        let mut b = Bench::new();
        b.wanted = None;
        b.run(1000);
        b.wifi = false;
        b.run(1000);
        assert_eq!(b.choice.carrier(), Rtl);
        b.moves();
        // Wi-Fi is back and stays: nobody decided on the way back.
        b.wifi = true;
        b.run(60_000);
        assert_eq!(b.moves(), []);
        // The radio goes: that is not a choice.
        b.radio = false;
        b.run(100);
        assert_eq!(b.moves(), [(62_000, Wifi, Why::RadioLost)]);
    }

    #[test]
    fn a_decision_for_the_radio_is_followed_only_when_the_radio_is_heard() {
        let mut b = Bench::new();
        b.radio = false;
        b.run(1000);
        b.moves();
        b.wanted = Some(Rtl);
        b.run(1000);
        assert_eq!(b.moves(), []);
        b.radio = true;
        b.run(30_000);
        assert_eq!(b.moves(), [(2000, Rtl, Why::Asked)]);
        b.wanted = Some(Wifi);
        b.run(100);
        assert_eq!(b.moves(), [(32_000, Wifi, Why::WifiBack)]);
    }

    #[test]
    fn a_drone_found_on_the_radio_returns_after_ten_clean_seconds() {
        let mut b = Bench::new();
        b.wifi = false;
        b.run(5000);
        assert_eq!(b.moves(), [(0, Rtl, Why::Found)]);
        b.wifi = true;
        b.run(11_000);
        assert_eq!(b.moves(), [(15_000, Wifi, Why::WifiBack)]);
    }

    #[test]
    fn a_choice_taken_over_keeps_the_link_and_the_spacing() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut c = LinkChoice::taken_over(Rtl, start);
        let seen = Sight {
            wifi: true,
            wifi_clean: Duration::from_secs(60),
            radio: true,
        };
        assert_eq!(c.decide(at(19), seen, Some(Wifi)), None);
        assert_eq!(c.decide(at(20), seen, Some(Wifi)), Some(Why::WifiBack));
        assert!(!c.rested(at(39)));
    }

    #[test]
    fn a_silent_link_is_asked_before_it_is_given_up() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut h = Heard::default();
        assert!(!h.up(start) && !h.prompt(start));
        h.note(start);
        assert!(h.prompt(at(199)) && !h.prompt(at(200)));
        assert!(h.up(at(499)) && !h.up(at(500)));
        h.note(at(400));
        assert_eq!(h.clean(at(800)), Duration::from_millis(400));
        assert_eq!(h.clean(at(900)), Duration::ZERO);
    }
}
