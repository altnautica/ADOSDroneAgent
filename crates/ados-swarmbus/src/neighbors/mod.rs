//! The neighbour table: what every node knows about every other node in its
//! fleet, and the counters that make the bus diagnosable.
//!
//! This is the decentralized layer's whole data structure. On a drone it is the
//! input to separation, flocking and formation control; on a ground station it is
//! what the operator's fleet view renders. Both read the same table built from the
//! same broadcasts, so the ground station is a *listener*, not a hub — powering it
//! off does not change what any drone knows.
//!
//! The table is deliberately small and total: one entry per fleet slot, no history,
//! no filtering, no extrapolation. Position smoothing and dead reckoning belong to
//! whoever consumes the published table (the onboard control loop reads it off
//! `swarm.sock` and projects it into its own frame).

pub mod counters;
pub mod replay;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ados_link_model::config::SLOT_GROUND;
use ados_swarm::table::SwarmOwn;
use ados_swarm::{Directive, FleetOrders, FleetState, Merged};

use crate::beacon::SwarmBeacon;
use crate::crypto::{SenderNonce, NONCE_PREFIX_LEN};
use crate::orders::OrderBook;

pub use counters::SwarmCounters;
use replay::SenderVerdict;
pub use replay::{SenderMarks, REPLAY_STATE_PATH};

use ados_swarm::NEIGHBOR_STALE;

/// Hard cap on table size. A legal fleet cannot reach it
/// ([`ados_link_model::config::FLEET_MAX_SLOTS`] is 24); it bounds the table against a garbage or hostile
/// slot flood, since `slot` is a `u8` and 255 distinct values are expressible.
pub const MAX_NEIGHBORS: usize = 64;

/// One tracked peer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Neighbor {
    pub beacon: SwarmBeacon,
    /// Receipt time on ADOS time (`ados_time::InstantClock`): monotonic, so
    /// staleness survives an NTP step or a clock that never set, and on a
    /// simulated node it ages at the simulator's speed. Every `now` this table
    /// is given comes from the same clock.
    pub received_at: Instant,
    /// Radiotap antenna signal in dBm, or `None` when the capture carried none.
    pub rssi_dbm: Option<i8>,
    /// The nonce prefix the beacon was sealed under: the sender's identity on the
    /// bus for its current run. Distinct for two senders that share a slot, which
    /// is what lets separation tell a misprovisioned same-slot pair apart.
    pub sender: [u8; NONCE_PREFIX_LEN],
}

impl Neighbor {
    /// How long ago this beacon arrived.
    pub fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.received_at)
    }

    /// Whether this entry is past [`NEIGHBOR_STALE`].
    pub fn is_stale(&self, now: Instant) -> bool {
        self.age(now) >= NEIGHBOR_STALE
    }
}

/// What [`NeighborTable::record`] did with one authenticated beacon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// Recorded for its slot.
    Accepted,
    /// Recorded, but it carries this node's own slot: another node is provisioned
    /// with our slot. Kept in the table so separation sees the aircraft, and
    /// counted as a slot conflict.
    OwnSlotConflict,
    /// Not recorded, not a fault: a beacon claiming the ground slot, or a table
    /// already at its cap.
    Ignored,
    /// Not recorded: a frame already seen, or from a sender run the slot has moved
    /// on from.
    Replayed,
    /// Not recorded: a second live sender on a peer's slot. The first one heard
    /// keeps the slot.
    SecondSender,
}

/// Every peer this node currently hears, keyed by fleet slot.
#[derive(Debug)]
pub struct NeighborTable {
    /// `BTreeMap` rather than a hash map so iteration is slot-ordered: the
    /// operator's table and the JSON payload are stable frame to frame, which
    /// matters more than lookup speed at N=24.
    by_slot: BTreeMap<u8, Neighbor>,
    own_slot: u8,
    /// This node's own nonce prefix, once the radio half has built its cipher.
    own_sender: Option<[u8; NONCE_PREFIX_LEN]>,
    /// The monitor interface the bus is listening on, `None` while the radio is
    /// not open. Published so a bus that cannot hear is not read as empty sky.
    radio_iface: Option<String>,
    counters: SwarmCounters,
    senders: SenderMarks,
    /// Whether the bus authenticates frames under a bound fleet key. False on a
    /// node running the cold-start key, whose frames anyone can forge from the
    /// public source; consumers that steer on the table refuse it then.
    fleet_key_bound: bool,
    /// The fleet orders this node holds. Beside the neighbours because the two
    /// are read and changed together: who is behind on an order, and whom a new
    /// one releases.
    orders: OrderBook,
    /// What this node's own beacon says, `None` on a ground station.
    own: Option<SwarmOwn>,
    /// The last return height heard from each slot, kept after it goes silent.
    return_alts: BTreeMap<u8, f64>,
}

impl NeighborTable {
    /// A table for the node in `own_slot`, with no sender history.
    ///
    /// This node's own looped-back transmissions never reach the table: the
    /// receive path recognises them by the cipher's nonce prefix, which identifies
    /// this process on the bus. The own slot is kept to tell a peer that CLAIMS our
    /// slot apart from the rest (see [`Recorded::OwnSlotConflict`]).
    pub fn new(own_slot: u8) -> Self {
        Self::with_sender_marks(own_slot, SenderMarks::default())
    }

    /// A table for the node in `own_slot` that resumes the replay window `senders`
    /// left by an earlier run (see [`SenderMarks::load`]).
    pub fn with_sender_marks(own_slot: u8, senders: SenderMarks) -> Self {
        Self {
            by_slot: BTreeMap::new(),
            own_slot,
            own_sender: None,
            radio_iface: None,
            counters: SwarmCounters::default(),
            senders,
            fleet_key_bound: false,
            orders: OrderBook::default(),
            own: None,
            return_alts: BTreeMap::new(),
        }
    }

    /// This table resuming the fleet orders an earlier run left.
    pub fn with_orders(mut self, orders: OrderBook) -> Self {
        self.orders = orders;
        self
    }

    /// The fleet orders held.
    pub fn orders(&self) -> &FleetState {
        self.orders.state()
    }

    /// The order book, for its persistence.
    pub fn order_book_mut(&mut self) -> &mut OrderBook {
        &mut self.orders
    }

    /// The highest order epoch any neighbour reported.
    fn heard_epoch(&self) -> u32 {
        self.by_slot
            .values()
            .map(|n| n.beacon.epoch)
            .max()
            .unwrap_or(0)
    }

    /// Take whatever is newer in a peer's authenticated orders.
    pub fn merge_orders(&mut self, orders: &FleetOrders, now: Instant) -> Merged {
        let merged = self.orders.merge(orders, now);
        if merged.directive {
            self.release_ghosts(now);
        }
        merged
    }

    /// Latch a fleet stop, or release it, and return its epoch.
    pub fn latch(&mut self, stop: bool, floor: u32, now: Instant) -> u32 {
        self.orders.latch(stop, self.heard_epoch(), floor, now)
    }

    /// Issue a directive and return its epoch, `None` while the fleet is stopped.
    pub fn direct(
        &mut self,
        directive: Directive,
        ttl: Duration,
        floor: u32,
        now: Instant,
    ) -> Option<u32> {
        let epoch = self
            .orders
            .direct(directive, ttl, self.heard_epoch(), floor, now)?;
        self.release_ghosts(now);
        Some(epoch)
    }

    /// The orders to broadcast now, or `None` when everybody heard holds them
    /// already, or this node runs the cold-start key.
    pub fn orders_due(&self, now: Instant) -> Option<FleetOrders> {
        let peers = self
            .by_slot
            .values()
            .filter(|n| !n.is_stale(now))
            .map(|n| (n.beacon.epoch, n.beacon.stop_latched));
        (self.fleet_key_bound && self.orders.due(now, peers))
            .then(|| self.orders.state().orders(now))
    }

    /// Drop the ghosts the directive in force leaves out: the operator has
    /// accounted for them.
    fn release_ghosts(&mut self, now: Instant) {
        if let Some((_, d)) = self.orders.state().in_force(now).directive {
            self.by_slot
                .retain(|slot, n| !n.is_stale(now) || d.slots.contains(*slot));
        }
    }

    /// What this node's own beacon says.
    pub fn own(&self) -> Option<&SwarmOwn> {
        self.own.as_ref()
    }

    /// Record what this node's next beacon says.
    pub fn set_own(&mut self, own: Option<SwarmOwn>) {
        self.own = own;
    }

    /// The last return height heard from `slot`, metres above its home.
    pub fn return_alt_m(&self, slot: u8) -> Option<f64> {
        self.return_alts.get(&slot).copied()
    }

    /// The serialized replay window when it changed since the last call; see
    /// [`SenderMarks::take_unsaved`].
    pub fn take_unsaved_sender_marks(&mut self) -> Option<Vec<u8>> {
        self.senders.take_unsaved()
    }

    /// Flag the replay window as unsaved again after a failed write.
    pub fn mark_sender_marks_unsaved(&mut self) {
        self.senders.mark_unsaved();
    }

    /// Whether frames are authenticated under a bound fleet key.
    pub fn fleet_key_bound(&self) -> bool {
        self.fleet_key_bound
    }

    /// Record which key the bus authenticates under. The radio supervisor calls
    /// this whenever it (re)builds its cipher.
    pub fn set_fleet_key_bound(&mut self, bound: bool) {
        self.fleet_key_bound = bound;
    }

    /// This node's own fleet slot.
    pub fn own_slot(&self) -> u8 {
        self.own_slot
    }

    /// This node's own nonce prefix, or `None` before the radio half has opened.
    pub fn own_sender(&self) -> Option<[u8; NONCE_PREFIX_LEN]> {
        self.own_sender
    }

    /// Record this node's own nonce prefix. The cipher keeps its prefix across a
    /// re-key, so this is set once per process in practice.
    pub fn set_own_sender(&mut self, prefix: [u8; NONCE_PREFIX_LEN]) {
        self.own_sender = Some(prefix);
    }

    /// The interface the radio is open on, or `None` while it is not open.
    pub fn radio_iface(&self) -> Option<&str> {
        self.radio_iface.as_deref()
    }

    /// Record the radio as open on `iface`, or closed with `None`. The radio
    /// supervisor calls this on every open and every teardown.
    pub fn set_radio_iface(&mut self, iface: Option<String>) {
        self.radio_iface = iface;
    }

    /// Whether a peer is beaconing this node's own slot at `now`. Always false on
    /// a ground station, whose slot no beacon may carry.
    pub fn slot_conflict(&self, now: Instant) -> bool {
        self.own_slot != SLOT_GROUND && self.get(self.own_slot).is_some_and(|n| !n.is_stale(now))
    }

    /// The published counters, with the live table size folded in.
    pub fn counters(&self) -> SwarmCounters {
        self.counters
    }

    /// How many neighbours are currently tracked, ghosts included.
    pub fn len(&self) -> usize {
        self.by_slot.len()
    }

    /// Whether no neighbour is currently tracked. The onboard autonomy layer
    /// treats this as "fly nothing": with no neighbours there is no formation and
    /// no separation solution, so it emits no setpoints and lets the FC hold.
    pub fn is_empty(&self) -> bool {
        self.by_slot.is_empty()
    }

    /// Slot-ordered iteration over every tracked neighbour.
    pub fn iter(&self) -> impl Iterator<Item = (&u8, &Neighbor)> {
        self.by_slot.iter()
    }

    /// One neighbour by slot.
    pub fn get(&self, slot: u8) -> Option<&Neighbor> {
        self.by_slot.get(&slot)
    }

    /// Count a transmitted beacon.
    pub fn record_tx(&mut self) {
        self.counters.beacons_tx += 1;
    }

    /// Count a frame rejected for a foreign magic.
    pub fn record_bad_magic(&mut self) {
        self.counters.beacons_bad_magic += 1;
    }

    /// Count a frame whose authentication tag did not verify.
    pub fn record_bad_tag(&mut self) {
        self.counters.beacons_bad_tag += 1;
    }

    /// Record an authenticated beacon sealed under `sender`'s nonce, replacing any
    /// previous entry for its slot.
    ///
    /// Refused, without an entry change:
    ///
    /// - **Slot 0**: a ground station emitting a beacon it has no business
    ///   emitting. Not a fault.
    /// - **A replay**: see [`replay`]. Counted as `beacons_replayed`.
    /// - **A second live sender on a peer's slot**: counted as
    ///   `beacons_slot_conflict`.
    /// - **A full table**: only reachable with illegal slots present.
    ///
    /// A peer claiming **this node's own slot** is recorded and counted as a slot
    /// conflict. Dropping it as loopback would leave two same-slot drones blind to
    /// each other, which is the one pair separation most needs to see.
    ///
    /// A slot above [`ados_link_model::config::FLEET_MAX_SLOTS`] is deliberately **accepted**. It is a
    /// misprovisioned fleet member, and the honest response is to make it visible
    /// on the operator's screen — a silent drop would hide the exact
    /// misconfiguration that causes the FEC thrash the slot registry exists to
    /// prevent.
    pub fn record(
        &mut self,
        beacon: SwarmBeacon,
        sender: SenderNonce,
        rssi_dbm: Option<i8>,
        now: Instant,
    ) -> Recorded {
        if beacon.slot == SLOT_GROUND {
            return Recorded::Ignored;
        }
        let slot_live = self
            .by_slot
            .get(&beacon.slot)
            .is_some_and(|n| !n.is_stale(now));
        match self.senders.verdict(beacon.slot, sender, slot_live) {
            SenderVerdict::Fresh => {}
            SenderVerdict::Replayed => {
                self.counters.beacons_replayed += 1;
                return Recorded::Replayed;
            }
            SenderVerdict::SecondSender => {
                self.counters.beacons_slot_conflict += 1;
                return Recorded::SecondSender;
            }
        }
        if self.by_slot.len() >= MAX_NEIGHBORS && !self.by_slot.contains_key(&beacon.slot) {
            return Recorded::Ignored;
        }
        self.senders.accept(beacon.slot, sender);
        self.by_slot.insert(
            beacon.slot,
            Neighbor {
                beacon,
                received_at: now,
                rssi_dbm,
                sender: sender.prefix,
            },
        );
        self.counters.beacons_rx += 1;
        if let Some(alt) = beacon.return_alt_m() {
            self.return_alts.insert(beacon.slot, alt);
        }
        if beacon.slot == self.own_slot {
            self.counters.beacons_slot_conflict += 1;
            Recorded::OwnSlotConflict
        } else {
            Recorded::Accepted
        }
    }

    /// [`Self::record`] with a fresh nonce from the slot's current run, for tests
    /// that exercise the table rather than the replay window.
    #[cfg(test)]
    pub(crate) fn record_next(
        &mut self,
        beacon: SwarmBeacon,
        rssi_dbm: Option<i8>,
        now: Instant,
    ) -> Recorded {
        let sender = self.senders.next_for(beacon.slot);
        self.record(beacon, sender, rssi_dbm, now)
    }

    /// Drop every neighbour [`ados_swarm::neighbor::retained`] no longer keeps,
    /// counting each: at [`NEIGHBOR_STALE`] one that was on the ground, much later
    /// one that was flying, which stays in the table as a ghost to keep clear of.
    /// Returns how many were dropped.
    pub fn prune(&mut self, now: Instant) -> usize {
        let before = self.by_slot.len();
        self.by_slot
            .retain(|_, n| ados_swarm::neighbor::retained(n.beacon.airborne, n.age(now)));
        let dropped = before - self.by_slot.len();
        self.counters.beacons_stale_dropped += dropped as u64;
        dropped
    }
}

#[cfg(test)]
mod tests;
