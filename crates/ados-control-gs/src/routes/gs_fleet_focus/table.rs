//! Who is watching which drone at full quality.
//!
//! A viewer holds a lease per drone and renews it. A drone is in focus while
//! anyone holds one, however many do. When one drone too many comes into
//! focus, the drone focused longest ago makes room and its holders are marked
//! as displaced: their renewals are refused, so two viewers do not take the
//! place from each other for ever. A displaced holder asks afresh by letting
//! go first, or by staying silent for its lease time.
//!
//! The clock is passed in.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Focus {
    /// Where this drone stands in the order of coming into focus.
    order: u64,
    /// When each holder's lease ends.
    holders: BTreeMap<String, Instant>,
}

/// What a request for focus came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grant {
    /// In focus; `released` made room for it.
    Granted { released: Vec<String> },
    /// This holder lost the drone's focus to another drone.
    Displaced,
}

#[derive(Debug, Default)]
pub struct FocusTable {
    drones: BTreeMap<String, Focus>,
    /// Holders that lost a drone's focus, and when each mark ends.
    displaced: BTreeMap<(String, String), Instant>,
    next_order: u64,
}

impl FocusTable {
    /// Drop what has run out by `now`.
    fn prune(&mut self, now: Instant) {
        self.drones.retain(|_, focus| {
            focus.holders.retain(|_, ends| *ends > now);
            !focus.holders.is_empty()
        });
        self.displaced.retain(|_, ends| *ends > now);
    }

    /// Take the drones focused longest out of focus until `room` are left.
    fn shrink_to(&mut self, room: usize) -> Vec<String> {
        let mut released = Vec::new();
        while self.drones.len() > room {
            let Some(oldest) = self
                .drones
                .iter()
                .min_by_key(|(_, focus)| focus.order)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            if let Some(focus) = self.drones.remove(&oldest) {
                for (holder, ends) in focus.holders {
                    self.displaced.insert((oldest.clone(), holder), ends);
                }
            }
            released.push(oldest);
        }
        released
    }

    /// Give `holder` focus on `drone` for `ttl`, or renew it, with at most
    /// `max` drones in focus.
    pub fn acquire(
        &mut self,
        drone: &str,
        holder: &str,
        ttl: Duration,
        max: usize,
        now: Instant,
    ) -> Grant {
        self.prune(now);
        let ends = now + ttl;
        let mark = (drone.to_string(), holder.to_string());
        if !self.drones.contains_key(drone) {
            if let Some(until) = self.displaced.get_mut(&mark) {
                *until = ends;
                return Grant::Displaced;
            }
        }
        // Joining a drone someone else has in focus takes nobody's place.
        self.displaced.remove(&mark);
        let mut released = Vec::new();
        if !self.drones.contains_key(drone) {
            released = self.shrink_to(max.max(1) - 1);
            self.next_order += 1;
        }
        let order = self.next_order;
        self.drones
            .entry(drone.to_string())
            .or_insert_with(|| Focus {
                order,
                holders: BTreeMap::new(),
            })
            .holders
            .insert(holder.to_string(), ends);
        Grant::Granted { released }
    }

    /// Let go of `drone` for `holder`; whether it held a lease.
    pub fn release(&mut self, drone: &str, holder: &str, now: Instant) -> bool {
        self.prune(now);
        self.displaced
            .remove(&(drone.to_string(), holder.to_string()));
        let Some(focus) = self.drones.get_mut(drone) else {
            return false;
        };
        let held = focus.holders.remove(holder).is_some();
        if focus.holders.is_empty() {
            self.drones.remove(drone);
        }
        held
    }

    /// The drones in focus at `now`.
    pub fn focused(&mut self, now: Instant) -> BTreeSet<String> {
        self.prune(now);
        self.drones.keys().cloned().collect()
    }

    /// Hold the table to a limit that was lowered and to the drones `keep`
    /// still knows.
    pub fn settle(&mut self, max: usize, keep: impl Fn(&str) -> bool) {
        self.drones.retain(|id, _| keep(id));
        self.displaced.retain(|(id, _), _| keep(id));
        self.shrink_to(max.max(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(30);

    fn granted(released: &[&str]) -> Grant {
        Grant::Granted {
            released: released.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn one_drone_too_many_releases_the_one_focused_longest() {
        let t0 = Instant::now();
        let mut t = FocusTable::default();
        for id in ["d1", "d2"] {
            assert_eq!(t.acquire(id, "wall", TTL, 2, t0), granted(&[]));
        }
        // Renewing does not make d1 any newer.
        assert_eq!(t.acquire("d1", "wall", TTL, 2, t0), granted(&[]));
        assert_eq!(t.acquire("d3", "wall", TTL, 2, t0), granted(&["d1"]));
        assert_eq!(t.focused(t0), ["d2", "d3"].map(String::from).into());
    }

    #[test]
    fn a_displaced_holder_does_not_take_the_place_back_by_renewing() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut t = FocusTable::default();
        t.acquire("d1", "a", TTL, 1, t0);
        assert_eq!(t.acquire("d2", "b", TTL, 1, at(5)), granted(&["d1"]));
        // Refused for as long as it keeps renewing, past the first lease time.
        for s in [10, 20, 30, 40, 50] {
            assert_eq!(t.acquire("d1", "a", TTL, 1, at(s)), Grant::Displaced);
            assert_eq!(t.acquire("d2", "b", TTL, 1, at(s)), granted(&[]));
        }
        // Another viewer may ask for it.
        assert_eq!(t.acquire("d1", "c", TTL, 2, at(51)), granted(&[]));
        // And the first may then watch along.
        assert_eq!(t.acquire("d1", "a", TTL, 2, at(52)), granted(&[]));
    }

    #[test]
    fn letting_go_or_staying_silent_clears_the_mark() {
        let t0 = Instant::now();
        let mut t = FocusTable::default();
        t.acquire("d1", "a", TTL, 1, t0);
        t.acquire("d2", "b", TTL, 1, t0);
        assert!(!t.release("d1", "a", t0), "it held nothing");
        assert_eq!(t.acquire("d1", "a", TTL, 1, t0), granted(&["d2"]));
        assert_eq!(t.acquire("d2", "b", TTL, 1, t0), Grant::Displaced);
        // The first keeps watching; the second says nothing for its lease time.
        t.acquire("d1", "a", TTL, 1, t0 + TTL / 2);
        assert_eq!(t.acquire("d2", "b", TTL, 1, t0 + TTL), granted(&["d1"]));
    }

    #[test]
    fn two_holders_of_one_drone_use_one_place_until_both_are_gone() {
        let t0 = Instant::now();
        let mut t = FocusTable::default();
        t.acquire("d1", "a", TTL, 2, t0);
        t.acquire("d1", "b", TTL, 2, t0);
        assert_eq!(t.acquire("d2", "a", TTL, 2, t0), granted(&[]));
        assert!(t.release("d1", "a", t0));
        assert!(t.focused(t0).contains("d1"));
        assert!(t.release("d1", "b", t0));
        assert!(!t.focused(t0).contains("d1"));
    }

    #[test]
    fn a_lease_nobody_renews_ends() {
        let t0 = Instant::now();
        let mut t = FocusTable::default();
        t.acquire("d1", "a", TTL, 4, t0);
        assert_eq!(t.focused(t0 + TTL - Duration::from_millis(1)).len(), 1);
        assert!(t.focused(t0 + TTL).is_empty());
    }

    #[test]
    fn a_lower_limit_and_a_removed_drone_take_effect() {
        let t0 = Instant::now();
        let mut t = FocusTable::default();
        for id in ["d1", "d2", "d3"] {
            t.acquire(id, "a", TTL, 4, t0);
        }
        t.settle(1, |id| id != "d3");
        assert_eq!(t.focused(t0), ["d2".to_string()].into());
    }
}
