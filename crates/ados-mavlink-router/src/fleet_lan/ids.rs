//! Which MAVLink system id each drone's autopilot uses.
//!
//! A drone is its fleet slot here. Its system id is only what its frames and the
//! ones for it carry: autopilots leave the factory on the same one, and a drone
//! may take another at any time. Whoever names a drone by it is asking this
//! table, and gets no answer unless one drone alone can be meant.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ados_protocol::mavlink::{autopilot_heartbeat_system_id, sys_comp};

/// How long a drone nothing hears any more is still taken to be on the id it
/// last used.
const KNOWN_FOR: Duration = Duration::from_secs(15);

/// How long an id a drone used counts as in use by it. While two drones used
/// one this lately, the id names neither.
const USED_FOR: Duration = Duration::from_secs(60);

/// One drone's autopilot.
struct Autopilot {
    /// Its `(system, component)` id now.
    id: (u8, u8),
    heard: Instant,
    /// The system ids it used, and when last.
    used: HashMap<u8, Instant>,
}

/// The autopilot heard from each slot.
#[derive(Default)]
pub(super) struct SystemIds {
    by_slot: BTreeMap<u8, Autopilot>,
}

impl SystemIds {
    /// Record `frame`, which the drone on `slot` sent. A flight controller
    /// passes on other components' traffic too, a ground station's heartbeat
    /// among it, so only the autopilot's own HEARTBEAT says who it is.
    pub(super) fn note(&mut self, slot: u8, frame: &[u8], now: Instant) {
        let Some(from) = sys_comp(frame) else { return };
        let known = self.by_slot.get_mut(&slot);
        if let Some(a) = known.filter(|a| a.id == from) {
            a.heard = now;
            a.used.insert(from.0, now);
            return;
        }
        if autopilot_heartbeat_system_id(frame).is_none() {
            return;
        }
        let autopilot = self.by_slot.entry(slot).or_insert_with(|| Autopilot {
            id: from,
            heard: now,
            used: HashMap::new(),
        });
        autopilot.id = from;
        autopilot.heard = now;
        autopilot.used.insert(from.0, now);
        autopilot
            .used
            .retain(|_, at| now.saturating_duration_since(*at) < USED_FOR);
    }

    /// The system id of the drone on `slot` now, and how long ago it was heard.
    pub(super) fn of(&self, slot: u8, now: Instant) -> Option<(u8, Duration)> {
        let a = self.by_slot.get(&slot)?;
        let age = now.saturating_duration_since(a.heard);
        (age < KNOWN_FOR).then_some((a.id.0, age))
    }

    /// The system id the drone on `slot` last used, however long ago: it keeps it
    /// until its autopilot names another. `None` before it was first heard.
    pub(super) fn last(&self, slot: u8) -> Option<u8> {
        self.by_slot.get(&slot).map(|a| a.id.0)
    }

    /// The slot of the one drone `id` can mean: it is on it, and no other drone
    /// used it lately.
    pub(super) fn only_user(&self, id: u8, now: Instant) -> Option<u8> {
        let lately = |a: &Autopilot| {
            let used = a.used.get(&id);
            used.is_some_and(|at| now.saturating_duration_since(*at) < USED_FOR)
        };
        let mut users = self.by_slot.iter().filter(|(_, a)| lately(a));
        let (slot, a) = users.next()?;
        (users.next().is_none() && a.id.0 == id).then_some(*slot)
    }
}

/// How long after a start an id that one drone was heard on may still turn out
/// to be another's as well. Past it a drone that is there was heard.
pub(super) const SETTLED_AFTER: Duration = KNOWN_FOR;
