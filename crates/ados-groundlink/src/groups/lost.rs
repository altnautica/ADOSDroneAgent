//! When each registered drone was last heard, and which ones to listen for on
//! every channel.
//!
//! The registry says which group a drone is on, but the drone may be elsewhere:
//! this station lost power while it moved, it was paired again, its settings were
//! reset, or its group was given another channel. So every running group also
//! listens for a drone that has been quiet for [`QUIET`], and for one that has not
//! been heard since this service started. It is taken for wherever it is heard.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::Heard;

/// A drone beacons every ten seconds, so this many are missing in a row.
const QUIET: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Ear {
    last: Option<Heard>,
    /// When `last` changed.
    since: Instant,
}

/// How long each registered drone has been quiet, by slot.
#[derive(Debug, Default)]
pub(super) struct LostDrones(BTreeMap<u8, Ear>);

impl LostDrones {
    /// Take what is heard of the drone on `slot` now; the channel it named when it
    /// was heard anew.
    pub(super) fn hear(&mut self, slot: u8, heard: Option<Heard>, now: Instant) -> Option<u8> {
        let ear = Ear {
            last: heard,
            since: now,
        };
        match self.0.get_mut(&slot) {
            Some(known) if known.last == heard => None,
            Some(known) => {
                *known = ear;
                heard.map(|h| h.channel)
            }
            // What was heard before it was watched says nothing about now.
            None => {
                self.0.insert(slot, ear);
                None
            }
        }
    }

    /// Watch only the drones on `slots`.
    pub(super) fn retain(&mut self, slots: impl Fn(u8) -> bool) {
        self.0.retain(|slot, _| slots(*slot));
    }

    /// The drones to listen for everywhere.
    pub(super) fn quiet(&self, now: Instant) -> impl Iterator<Item = u8> + '_ {
        self.0
            .iter()
            .filter(move |(_, ear)| {
                ear.last.is_none() || now.saturating_duration_since(ear.since) >= QUIET
            })
            .map(|(slot, _)| *slot)
    }
}
