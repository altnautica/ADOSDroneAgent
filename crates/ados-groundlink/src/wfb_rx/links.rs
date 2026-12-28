//! The measured downlink of every fleet slot whose video this station decodes,
//! and which of them is the served one.
//!
//! The served slot is the drone a radio group reports its link by: the drone
//! the station shows, or the generation's primary in a group that does not hold
//! that drone. Everything that describes "the link" (the sidecar, the telemetry
//! series, the plane stats) reads that slot, so the numbers always belong to
//! one drone.
//! Link feedback goes to each measured drone about its own downlink.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ados_link_model::link_quality::LinkStats;

/// How long an interval describes its slot. A running receiver reports every
/// second, so past this the receiver has stopped and its last interval says
/// nothing about now.
pub const LINK_FRESH: Duration = Duration::from_secs(3);

/// The drone a radio group reports its link by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServedDrone {
    pub slot: u8,
    /// `None` for a slot no registered drone holds.
    pub device_id: Option<String>,
    /// It is the one drone whose link the station publishes. A group that does
    /// not hold that drone reports by its own first one.
    pub shown: bool,
}

#[derive(Debug, Default)]
struct Links {
    served: ServedDrone,
    /// The last stats interval of every slot, with when it was recorded.
    measured: BTreeMap<u8, (Instant, LinkStats)>,
}

/// Clones share one state.
#[derive(Debug, Clone, Default)]
pub struct SlotLinks(Arc<Mutex<Links>>);

fn fresh(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < LINK_FRESH
}

impl SlotLinks {
    pub fn new(served: ServedDrone) -> Self {
        let links = Self::default();
        links.serve(served);
        links
    }

    fn lock(&self) -> MutexGuard<'_, Links> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Name the served drone.
    pub fn serve(&self, drone: ServedDrone) {
        self.lock().served = drone;
    }

    /// Record `slot`'s interval; returns the served drone when it is `slot`,
    /// which makes this interval the one to publish.
    pub fn record(&self, slot: u8, stats: LinkStats, now: Instant) -> Option<ServedDrone> {
        let mut links = self.lock();
        links.measured.insert(slot, (now, stats));
        (links.served.slot == slot).then(|| links.served.clone())
    }

    /// Whether the served drone is the one the station publishes.
    pub fn publishes(&self) -> bool {
        self.lock().served.shown
    }

    /// The served drone's current interval; the no-measurement default while
    /// its receiver reports none.
    pub fn served(&self, now: Instant) -> LinkStats {
        let links = self.lock();
        links
            .measured
            .get(&links.served.slot)
            .filter(|(at, _)| fresh(*at, now))
            .map(|(_, stats)| stats.clone())
            .unwrap_or_default()
    }

    /// Every slot whose receiver is reporting, with its current interval.
    pub fn measured(&self, now: Instant) -> Vec<(u8, LinkStats)> {
        self.lock()
            .measured
            .iter()
            .filter(|(_, (at, _))| fresh(*at, now))
            .map(|(slot, (_, stats))| (*slot, stats.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(packets_received: i64) -> LinkStats {
        LinkStats {
            packets_received,
            ..LinkStats::default()
        }
    }

    fn drone(slot: u8) -> ServedDrone {
        ServedDrone {
            slot,
            device_id: Some(format!("drone-{slot}")),
            shown: true,
        }
    }

    #[test]
    fn the_link_is_the_served_slot_s_and_follows_it() {
        let now = Instant::now();
        let links = SlotLinks::new(drone(1));
        assert_eq!(links.record(1, stats(100), now), Some(drone(1)));
        assert_eq!(links.record(2, stats(200), now), None);
        assert_eq!(links.served(now).packets_received, 100);

        links.serve(drone(2));
        assert_eq!(links.served(now).packets_received, 200);
        assert_eq!(links.record(1, stats(101), now), None);
        assert_eq!(links.record(2, stats(201), now), Some(drone(2)));
    }

    #[test]
    fn a_stopped_receiver_leaves_no_reading_behind() {
        let start = Instant::now();
        let links = SlotLinks::new(drone(2));
        links.record(2, stats(200), start);
        let later = start + LINK_FRESH;
        links.record(1, stats(100), later);
        assert!(!links.served(later).is_measured());
        // The other drone's reading never stands in for it.
        let measured = links.measured(later);
        assert_eq!(measured.len(), 1);
        assert_eq!(measured[0].0, 1);
    }
}
