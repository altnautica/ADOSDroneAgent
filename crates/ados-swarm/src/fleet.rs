//! Fleet orders: one stop, its release, and one directive for the whole group.
//!
//! Every node holds a [`FleetState`] and broadcasts it whole as [`FleetOrders`],
//! so a node that missed an order learns it from any other node that has it. The
//! state is two registers, each ordered by an epoch that only rises:
//!
//! * the LATCH: stopped or not. A stop clears any directive and stays until an
//!   explicit release with a higher epoch. At equal epochs the stop wins.
//! * the DIRECTIVE: a behaviour, its shape and slots, and a goal, in force until
//!   it expires. Only one issued after the latch last moved is ever flown.
//!
//! An epoch at or below the one already held changes nothing, which is what
//! refuses a replayed order. Expiry travels as time LEFT, never as a wall-clock
//! instant: aircraft clocks disagree, and hearing an order again can only
//! shorten it. An expired directive never comes back under its own epoch.
//!
//! Authentication is the transport's job: a host must merge only orders it has
//! verified came from its own fleet.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::controller::SwarmMode;
use crate::formation::FormationName;
use crate::geo::GeoOrigin;

/// The highest slot a [`SlotSet`] can hold.
pub const MAX_SLOT: u8 = 32;

/// Longest a directive stays in force without a newer one.
pub const MAX_DIRECTIVE_TTL: Duration = Duration::from_secs(600);

/// A set of fleet slots, `1..=`[`MAX_SLOT`]. Slots outside the range are never
/// members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlotSet(u32);

impl SlotSet {
    /// The set whose bit `n - 1` is slot `n`.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Bit `n - 1` for each member slot `n`.
    pub const fn bits(self) -> u32 {
        self.0
    }

    fn mask(slot: u8) -> u32 {
        if (1..=MAX_SLOT).contains(&slot) {
            1 << (slot - 1)
        } else {
            0
        }
    }

    /// Add `slot`; one outside the range changes nothing.
    pub fn insert(&mut self, slot: u8) {
        self.0 |= Self::mask(slot);
    }

    /// Whether `slot` is a member.
    pub fn contains(self, slot: u8) -> bool {
        self.0 & Self::mask(slot) != 0
    }

    /// Whether the set has no member.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The members, lowest first.
    pub fn iter(self) -> impl Iterator<Item = u8> {
        (1..=MAX_SLOT).filter(move |s| self.contains(*s))
    }
}

impl FromIterator<u8> for SlotSet {
    fn from_iter<T: IntoIterator<Item = u8>>(slots: T) -> Self {
        let mut out = Self::default();
        for s in slots {
            out.insert(s);
        }
        out
    }
}

/// A geodetic point with its altitude above mean sea level, the one altitude
/// every aircraft in a fleet measures from the same place.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GeoPoint {
    /// Latitude, degrees.
    #[serde(rename = "lat")]
    pub lat_deg: f64,
    /// Longitude, degrees.
    #[serde(rename = "lon")]
    pub lon_deg: f64,
    /// Altitude above mean sea level, metres.
    pub alt_msl_m: f64,
}

impl GeoPoint {
    /// The point as a local offset from `origin`, whose altitude is above mean
    /// sea level too.
    pub fn from_origin(&self, origin: &GeoOrigin) -> crate::geo::Ned {
        origin.to_ned(self.lat_deg, self.lon_deg, self.alt_msl_m)
    }
}

/// What the listed slots fly together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Directive {
    /// The behaviour. `Hold` stops the listed slots' behaviour layer.
    pub mode: SwarmMode,
    /// The shape flown in formation.
    pub formation: FormationName,
    /// The formation spacing, metres.
    pub spacing_m: f64,
    /// Where the group goes: the formation's anchor or the flock's leader.
    /// `None` keeps the group where it is.
    pub goal: Option<GeoPoint>,
    /// The slots it is for. The formation table is built from exactly these, so
    /// every member builds the same one whoever it hears.
    pub slots: SlotSet,
}

/// One node's fleet state as it is broadcast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FleetOrders {
    /// Epoch of the last stop or release.
    pub latch_epoch: u32,
    /// Whether that was a stop.
    pub stopped: bool,
    /// Epoch of the last directive.
    pub directive_epoch: u32,
    /// That directive and how long it still has, `None` once it ended.
    pub directive: Option<(Directive, Duration)>,
}

/// What [`FleetState::merge`] took from another node's orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Merged {
    /// The stop latch moved.
    pub latch: bool,
    /// A newer directive epoch was taken (its directive may already be over).
    pub directive: bool,
}

impl Merged {
    /// Whether anything changed.
    pub const fn any(self) -> bool {
        self.latch || self.directive
    }
}

/// The orders in force now, as the control loop reads them.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OrdersInForce {
    /// The fleet is stopped.
    pub stopped: bool,
    /// The directive to fly and its epoch.
    pub directive: Option<(u32, Directive)>,
}

/// One node's fleet orders.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FleetState {
    latch_epoch: u32,
    stopped: bool,
    directive_epoch: u32,
    directive: Option<(Directive, Instant)>,
}

impl FleetState {
    /// The state a node restarts with: its latch and the epochs it has seen. A
    /// directive is never restored, so the node holds until a newer one.
    pub const fn restored(latch_epoch: u32, stopped: bool, directive_epoch: u32) -> Self {
        Self {
            latch_epoch,
            stopped,
            directive_epoch,
            directive: None,
        }
    }

    /// The highest epoch seen.
    pub fn epoch(&self) -> u32 {
        self.latch_epoch.max(self.directive_epoch)
    }

    /// Epoch of the last stop or release.
    pub const fn latch_epoch(&self) -> u32 {
        self.latch_epoch
    }

    /// Epoch of the last directive.
    pub const fn directive_epoch(&self) -> u32 {
        self.directive_epoch
    }

    /// Whether the fleet is stopped.
    pub const fn stopped(&self) -> bool {
        self.stopped
    }

    /// The next epoch to issue under: above everything this node has seen and
    /// `heard` (the highest epoch any peer reported), and at least `floor`. A
    /// floor that rises with time (UTC seconds) keeps a node that has heard
    /// nobody yet from issuing below the fleet.
    fn next_epoch(&self, heard: u32, floor: u32) -> u32 {
        self.epoch().max(heard).saturating_add(1).max(floor)
    }

    /// Latch a stop and return its epoch.
    pub fn stop(&mut self, heard: u32, floor: u32) -> u32 {
        self.latch(true, heard, floor)
    }

    /// Release the stop and return the release's epoch. No directive from
    /// before it flies again.
    pub fn release(&mut self, heard: u32, floor: u32) -> u32 {
        self.latch(false, heard, floor)
    }

    fn latch(&mut self, stopped: bool, heard: u32, floor: u32) -> u32 {
        self.latch_epoch = self.next_epoch(heard, floor);
        self.stopped = stopped;
        self.directive = None;
        self.latch_epoch
    }

    /// Issue a directive for `ttl` (at most [`MAX_DIRECTIVE_TTL`]) and return
    /// its epoch, or `None` while the fleet is stopped.
    pub fn direct(
        &mut self,
        directive: Directive,
        ttl: Duration,
        heard: u32,
        floor: u32,
        now: Instant,
    ) -> Option<u32> {
        if self.stopped {
            return None;
        }
        self.directive_epoch = self.next_epoch(heard, floor);
        self.directive = Some((directive, now + ttl.min(MAX_DIRECTIVE_TTL)));
        Some(self.directive_epoch)
    }

    /// Take whatever is newer in another node's authenticated orders. An older
    /// or already-held epoch changes nothing, except that a held directive never
    /// outlives the shortest time left anyone reported for it.
    pub fn merge(&mut self, heard: &FleetOrders, now: Instant) -> Merged {
        let mut out = Merged::default();
        let stop_tie = heard.latch_epoch == self.latch_epoch && heard.stopped && !self.stopped;
        if heard.latch_epoch > self.latch_epoch || (stop_tie && heard.latch_epoch > 0) {
            self.latch_epoch = heard.latch_epoch;
            self.stopped = heard.stopped;
            out.latch = true;
        }
        let ends = |ttl: Duration| now + ttl.min(MAX_DIRECTIVE_TTL);
        if heard.directive_epoch > self.directive_epoch {
            self.directive_epoch = heard.directive_epoch;
            self.directive = heard.directive.map(|(d, ttl)| (d, ends(ttl)));
            out.directive = true;
        } else if heard.directive_epoch == self.directive_epoch {
            if let (Some((_, end)), Some((_, ttl))) = (&mut self.directive, heard.directive) {
                *end = (*end).min(ends(ttl));
            }
        }
        if self.stopped || self.latch_epoch >= self.directive_epoch {
            self.directive = None;
        }
        out
    }

    /// This node's orders to broadcast now.
    pub fn orders(&self, now: Instant) -> FleetOrders {
        FleetOrders {
            latch_epoch: self.latch_epoch,
            stopped: self.stopped,
            directive_epoch: self.directive_epoch,
            directive: self
                .directive
                .map(|(d, end)| (d, end.saturating_duration_since(now)))
                .filter(|(_, left)| !left.is_zero()),
        }
    }

    /// What the control loop obeys now.
    pub fn in_force(&self, now: Instant) -> OrdersInForce {
        OrdersInForce {
            stopped: self.stopped,
            directive: self
                .orders(now)
                .directive
                .map(|(d, _)| (self.directive_epoch, d)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(60);

    fn directive(slots: &[u8]) -> Directive {
        Directive {
            mode: SwarmMode::Formation,
            formation: FormationName::Line,
            spacing_m: 10.0,
            goal: None,
            slots: slots.iter().copied().collect(),
        }
    }

    #[test]
    fn a_slot_set_holds_exactly_the_legal_slots_it_was_given() {
        let s: SlotSet = [3u8, 1, 32, 0, 33, 255].into_iter().collect();
        assert_eq!(s.iter().collect::<Vec<_>>(), vec![1, 3, 32]);
        assert!(!s.contains(0) && !s.contains(33) && !s.contains(2));
        assert_eq!(SlotSet::from_bits(s.bits()), s);
        assert!(SlotSet::default().is_empty());
    }

    #[test]
    fn a_stop_ends_the_directive_and_only_a_release_lifts_it() {
        let t = Instant::now();
        let mut s = FleetState::default();
        let e1 = s.direct(directive(&[1, 2]), TTL, 0, 0, t).unwrap();
        assert!(s.in_force(t).directive.is_some());
        let e2 = s.stop(0, 0);
        assert!(e2 > e1);
        assert_eq!(
            s.in_force(t),
            OrdersInForce {
                stopped: true,
                directive: None
            }
        );
        assert_eq!(s.direct(directive(&[1, 2]), TTL, 0, 0, t), None);
        let e3 = s.release(0, 0);
        assert!(e3 > e2);
        // The release does not bring the old directive back.
        assert_eq!(s.in_force(t), OrdersInForce::default());
        assert!(s.direct(directive(&[1, 2]), TTL, 0, 0, t).is_some());
    }

    #[test]
    fn an_epoch_rises_above_everything_heard_and_the_floor() {
        let mut s = FleetState::default();
        assert_eq!(s.stop(41, 0), 42);
        assert_eq!(s.release(0, 0), 43);
        assert_eq!(s.stop(0, 1_000), 1_000);
        assert_eq!(s.release(0, 500), 1_001);
    }

    #[test]
    fn replayed_orders_change_nothing() {
        let t = Instant::now();
        let mut issuer = FleetState::default();
        issuer.direct(directive(&[1, 2]), TTL, 0, 0, t).unwrap();
        let captured_go = issuer.orders(t);
        issuer.stop(0, 0);
        let captured_stop = issuer.orders(t);
        issuer.release(0, 0);
        let released = issuer.orders(t);

        let mut node = FleetState::default();
        assert!(node.merge(&captured_go, t).directive);
        assert!(node.merge(&captured_stop, t).latch);
        assert!(node.stopped() && node.in_force(t).directive.is_none());
        // The old go does not move a stopped node, nor the old stop a released one.
        assert_eq!(node.merge(&captured_go, t), Merged::default());
        assert!(node.stopped());
        node.merge(&released, t);
        assert!(!node.stopped());
        assert_eq!(node.merge(&captured_stop, t), Merged::default());
        assert_eq!(node.merge(&captured_go, t), Merged::default());
        assert_eq!(node.in_force(t), OrdersInForce::default());
    }

    #[test]
    fn a_directive_expires_and_hearing_it_again_never_extends_it() {
        let t = Instant::now();
        let mut issuer = FleetState::default();
        issuer.direct(directive(&[1]), TTL, 0, 0, t).unwrap();
        let captured = issuer.orders(t);
        let mut node = FleetState::default();
        node.merge(&captured, t);
        // The frame heard again 50 s later still claims 60 s left.
        let late = t + Duration::from_secs(50);
        node.merge(&captured, late);
        assert!(node.in_force(late).directive.is_some());
        let over = t + TTL;
        assert_eq!(node.in_force(over).directive, None);
        node.merge(&captured, over);
        assert_eq!(node.in_force(over).directive, None, "same epoch, over");
        assert_eq!(node.orders(over).directive, None, "nor is it passed on");
        // Time left is taken from whoever reports least.
        let mut other = FleetState::default();
        other.merge(&captured, t);
        other.merge(&issuer.orders(late), t);
        assert_eq!(
            other.in_force(t + Duration::from_secs(11)).directive,
            None,
            "10 s were left"
        );
    }

    #[test]
    fn a_directive_that_arrives_with_no_time_left_is_never_flown() {
        let t = Instant::now();
        let mut node = FleetState::default();
        let orders = FleetOrders {
            latch_epoch: 0,
            stopped: false,
            directive_epoch: 9,
            directive: Some((directive(&[1]), Duration::ZERO)),
        };
        node.merge(&orders, t);
        assert_eq!(node.in_force(t).directive, None);
        assert_eq!(node.epoch(), 9, "its epoch is spent");
    }

    #[test]
    fn a_stop_one_node_missed_reaches_an_issuer_with_a_higher_epoch() {
        let t = Instant::now();
        let (mut a, mut b) = (FleetState::default(), FleetState::default());
        b.stop(0, 10);
        // A never heard the stop and directs the fleet under a higher epoch.
        a.direct(directive(&[1, 2]), TTL, 0, 12, t).unwrap();
        let from_a = a.orders(t);
        b.merge(&from_a, t);
        assert!(b.stopped(), "only a release lifts a stop");
        assert_eq!(b.in_force(t).directive, None);
        a.merge(&b.orders(t), t);
        assert!(a.stopped());
        assert_eq!(a.in_force(t).directive, None);
        assert_eq!(a.epoch(), b.epoch(), "both hold the same state");
    }

    #[test]
    fn at_the_same_epoch_a_stop_beats_a_release() {
        let t = Instant::now();
        let (mut a, mut b) = (FleetState::default(), FleetState::default());
        a.stop(0, 7);
        b.release(0, 7);
        let (oa, ob) = (a.orders(t), b.orders(t));
        a.merge(&ob, t);
        b.merge(&oa, t);
        assert!(a.stopped() && b.stopped());
    }

    #[test]
    fn a_restart_keeps_the_stop_and_the_spent_epochs() {
        let t = Instant::now();
        let mut s = FleetState::default();
        s.direct(directive(&[1]), TTL, 0, 0, t).unwrap();
        let captured = s.orders(t);
        s.stop(0, 0);
        let mut back = FleetState::restored(s.latch_epoch(), s.stopped(), s.directive_epoch());
        assert!(back.stopped());
        back.release(0, 0);
        assert_eq!(back.merge(&captured, t), Merged::default());
        assert_eq!(back.in_force(t), OrdersInForce::default());
    }
}
