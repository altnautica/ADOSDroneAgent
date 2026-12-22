//! The mirrored mission and the captures it is replaced from.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::wire::ItemInt;
use super::MAX_ITEMS;

/// A capture with no progress for this long is dropped.
const CAPTURE_STALE: Duration = Duration::from_secs(10);

/// The mirrored mission.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mirror {
    /// Bumped on every change of the mirror file.
    pub rev: u32,
    /// Whether a mirror exists (an empty mission is a mirror too).
    pub present: bool,
    /// Whether item 0 is the home position rather than a flown item.
    pub home_slot: bool,
    pub items: Vec<ItemInt>,
}

/// An in-progress capture of a mission run.
#[derive(Debug, Clone)]
pub(super) struct Capture {
    pub(super) count: u16,
    pub(super) items: BTreeMap<u16, ItemInt>,
    last: Instant,
}

impl Capture {
    pub(super) fn new(count: u16, now: Instant) -> Self {
        Self {
            count: count.min(MAX_ITEMS as u16),
            items: BTreeMap::new(),
            last: now,
        }
    }

    pub(super) fn put(&mut self, item: ItemInt, now: Instant) {
        if item.seq < self.count {
            self.items.insert(item.seq, item);
            self.last = now;
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.items.len() == usize::from(self.count)
    }

    /// No item arrived for [`CAPTURE_STALE`].
    pub(super) fn stale(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) > CAPTURE_STALE
    }
}
