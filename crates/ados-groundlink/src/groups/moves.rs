//! Drones between two radio groups, as the ground station follows them.
//!
//! Both groups listen for a moving drone, and what is sent to it goes out on
//! both. It moves by itself, having been told, and goes back by itself when it
//! hears nothing of this station on the new channel in time. So nothing counts
//! before the moment it decides: the first beacon it sends after that moment,
//! which names the channel it is on, says where it ended up. Until such a
//! beacon is heard the move stays open and both groups listen, for two minutes;
//! after that every group does, as for any drone that has gone quiet.
//!
//! A drone refuses an uplink session older than the newest it accepted, and
//! every group's transmitters run their own. So the group it moves to must
//! transmit on a session at least as new as the one it leaves, and after a move
//! that failed the old one must be at least as new as the one it tried.

use std::time::{Duration, Instant};

use ados_protocol::radio_groups::{GroupMove, MoveState};

/// How long a move may wait to be ready, or to be told to the drone, before it
/// is forgotten.
const UNTOLD_MAX: Duration = Duration::from_secs(30);
/// How long after a drone should have decided it is waited for. By then it is
/// quiet, and every group listens for it ([`super::lost`]).
const UNHEARD_MAX: Duration = Duration::from_secs(120);
/// How long a finished move that failed is still shown.
const SHOWN: Duration = Duration::from_secs(30);

/// What the table needs to know of the groups.
pub(super) trait GroupFacts {
    /// `group`'s receivers for `slot` run and its transmitters are up.
    fn listening(&self, group: &str, slot: u8) -> bool;
    /// The newest uplink session epoch `group` transmitted on, 0 before one.
    fn epoch(&self, group: &str) -> u64;
    fn channel(&self, group: &str) -> Option<u8>;
    /// Ask `group` to restart its transmitters on a session above `epoch`.
    fn raise(&mut self, group: &str, epoch: u64);
}

/// The last beacon heard from a drone: the channel it named and when it was
/// heard, in unix seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Heard {
    pub channel: u8,
    pub at_unix: f64,
}

#[derive(Debug)]
struct Entry {
    shown: GroupMove,
    /// When the entry reached the state it is in, or the drone was told.
    since: Instant,
}

#[derive(Debug, Default)]
pub(super) struct MoveTable(Vec<Entry>);

impl MoveTable {
    pub(super) fn list(&self) -> Vec<GroupMove> {
        self.0.iter().map(|e| e.shown.clone()).collect()
    }

    pub(super) fn get(&self, slot: u8) -> Option<&GroupMove> {
        self.0.iter().map(|e| &e.shown).find(|m| m.slot == slot)
    }

    /// Start a move, or take one over from before a restart. A finished one of
    /// the same drone gives way.
    pub(super) fn begin(&mut self, shown: GroupMove, now: Instant) {
        self.end(shown.slot);
        self.0.push(Entry { shown, since: now });
    }

    /// The drone was told to go and decides at `settles_at_ms`. Whether there
    /// is such a move and it is ready.
    pub(super) fn told(&mut self, slot: u8, settles_at_ms: u64, now: Instant) -> bool {
        let ready = self
            .0
            .iter_mut()
            .find(|e| e.shown.slot == slot && e.shown.state == MoveState::Ready);
        match ready {
            Some(e) => {
                e.shown.settles_at_ms = Some(settles_at_ms);
                e.since = now;
                true
            }
            None => false,
        }
    }

    pub(super) fn end(&mut self, slot: u8) {
        self.0.retain(|e| e.shown.slot != slot);
    }

    /// Advance every move. Whether any changed.
    pub(super) fn step(
        &mut self,
        groups: &mut impl GroupFacts,
        heard: impl Fn(&str) -> Option<Heard>,
        now: Instant,
    ) -> bool {
        let before = self.list();
        for e in &mut self.0 {
            let m = &mut e.shown;
            let was = m.state;
            let (old, new) = (groups.epoch(&m.from), groups.epoch(&m.to));
            match m.state {
                MoveState::Preparing | MoveState::Ready => {
                    if new < old {
                        groups.raise(&m.to, old);
                    }
                    if m.state == MoveState::Preparing
                        && new >= old
                        && groups.listening(&m.to, m.slot)
                    {
                        m.state = MoveState::Ready;
                    }
                    if let Some(at) = m.settles_at_ms {
                        let since = heard(&m.device_id)
                            .filter(|h| h.at_unix * 1000.0 > at as f64)
                            .map(|h| Some(h.channel));
                        if let Some(on) = since {
                            if on == groups.channel(&m.to) {
                                m.state = MoveState::Arrived;
                            } else if on == groups.channel(&m.from) {
                                m.state = MoveState::Returned;
                            }
                        }
                    }
                }
                MoveState::Returned if old < new => groups.raise(&m.from, new),
                // One that turned up there by itself waits for a session it takes.
                MoveState::Arrived if new < old => groups.raise(&m.to, old),
                MoveState::Returned | MoveState::Arrived => {}
            }
            if m.state != was {
                e.since = now;
                tracing::info!(slot = m.slot, from = %m.from, to = %m.to, state = ?m.state, "ground_group_move");
            }
        }
        self.0.retain(|e| {
            let age = now.saturating_duration_since(e.since);
            match e.shown.state {
                MoveState::Preparing | MoveState::Ready => {
                    let told = e.shown.settles_at_ms.is_some();
                    age < if told { UNHEARD_MAX } else { UNTOLD_MAX }
                }
                MoveState::Returned => age < SHOWN,
                // Until the registry names the new group.
                MoveState::Arrived => true,
            }
        });
        self.list() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Groups {
        listening: bool,
        epochs: BTreeMap<String, u64>,
        raised: Vec<(String, u64)>,
    }

    impl GroupFacts for Groups {
        fn listening(&self, _: &str, _: u8) -> bool {
            self.listening
        }
        fn epoch(&self, group: &str) -> u64 {
            self.epochs.get(group).copied().unwrap_or(0)
        }
        fn channel(&self, group: &str) -> Option<u8> {
            Some(if group == "g1" { 149 } else { 153 })
        }
        fn raise(&mut self, group: &str, epoch: u64) {
            self.raised.push((group.into(), epoch));
        }
    }

    fn groups(g1: u64, g2: u64) -> Groups {
        Groups {
            listening: true,
            epochs: BTreeMap::from([("g1".into(), g1), ("g2".into(), g2)]),
            raised: Vec::new(),
        }
    }

    fn table(now: Instant) -> MoveTable {
        let mut t = MoveTable::default();
        t.begin(
            GroupMove {
                slot: 3,
                device_id: "drone-0003".into(),
                from: "g1".into(),
                to: "g2".into(),
                ..Default::default()
            },
            now,
        );
        t
    }

    fn state(t: &MoveTable) -> MoveState {
        t.get(3).unwrap().state
    }

    const T: f64 = 1_800_000_000.0;
    const AT: u64 = 1_800_000_000_000;
    fn on(channel: u8, after: f64) -> Option<Heard> {
        Some(Heard {
            channel,
            at_unix: T + after,
        })
    }

    #[test]
    fn a_drone_heard_on_the_new_channel_after_it_decided_has_arrived() {
        let now = Instant::now();
        let (mut t, mut g) = (table(now), groups(10, 11));
        assert!(!t.told(3, AT, now), "nobody listens for it yet");
        t.step(&mut g, |_| None, now);
        assert!(t.told(3, AT, now));
        // Heard there while it could still go back: that settles nothing.
        t.step(&mut g, |_| on(153, -1.0), now);
        assert_eq!(state(&t), MoveState::Ready);
        t.step(&mut g, |_| on(153, 0.5), now);
        assert_eq!(state(&t), MoveState::Arrived);
        assert!(g.raised.is_empty());
    }

    #[test]
    fn a_new_group_with_an_older_session_is_raised_before_the_drone_may_go() {
        let now = Instant::now();
        let (mut t, mut g) = (table(now), groups(11, 10));
        t.step(&mut g, |_| None, now);
        assert_eq!(state(&t), MoveState::Preparing);
        assert_eq!(g.raised, [("g2".to_owned(), 11)]);
        g.epochs.insert("g2".into(), 12);
        t.step(&mut g, |_| None, now);
        assert_eq!(state(&t), MoveState::Ready);
    }

    #[test]
    fn a_drone_that_went_back_gets_an_uplink_it_still_accepts() {
        let now = Instant::now();
        let (mut t, mut g) = (table(now), groups(10, 12));
        t.step(&mut g, |_| None, now);
        t.told(3, AT, now);
        t.step(&mut g, |_| on(149, 1.0), now);
        assert_eq!(state(&t), MoveState::Returned);
        t.step(&mut g, |_| None, now);
        assert_eq!(g.raised, [("g1".to_owned(), 12)]);
        t.step(&mut g, |_| None, now + SHOWN);
        assert!(t.list().is_empty());
    }

    #[test]
    fn a_told_drone_is_waited_for_longer_than_one_nobody_told() {
        let now = Instant::now();
        let after = |secs| now + Duration::from_secs(secs);
        let (mut t, mut g) = (table(now), groups(1, 1));
        t.step(&mut g, |_| None, now);
        t.told(3, AT, now);
        t.step(&mut g, |_| None, after(119));
        assert_eq!(state(&t), MoveState::Ready);
        t.step(&mut g, |_| None, after(120));
        assert!(t.list().is_empty(), "it is looked for everywhere now");

        let mut t = table(now);
        t.step(&mut g, |_| None, now);
        t.step(&mut g, |_| None, after(30));
        assert!(t.list().is_empty());
    }
}
