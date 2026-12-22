//! What one end knows of its peer from the RadioCaps it hears: the latest
//! advertisement, the peer's slot clock and whether both ends hear each other
//! and run keyed hopping.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{
    device_id_hash, slot_clock_us_at, RadioCaps, CAPS_FRESH, CAPS_INTERVAL, CAPS_SWITCH_INTERVAL,
    FLAG_KEYED_HOP, FLAG_PEER_HEARD,
};

/// Clock samples the peer's slot-clock offset is taken over.
const OFFSET_SAMPLES: usize = 8;

/// A keyed advertisement whose sender hears this end's keyed advertisements.
const KEYED_BOTH: u8 = FLAG_KEYED_HOP | FLAG_PEER_HEARD;

/// The peer as its advertisements describe it.
#[derive(Debug)]
struct Peer {
    caps: RadioCaps,
    heard: Instant,
    /// Peer slot clock minus ours, one per advertisement, newest last.
    offsets: VecDeque<i64>,
    /// When the peer sent the first advertisement of its current run of
    /// [`KEYED_BOTH`] ones.
    both_since: Option<Instant>,
}

impl Peer {
    fn new(caps: RadioCaps, heard: Instant) -> Self {
        Self {
            caps,
            heard,
            offsets: VecDeque::with_capacity(OFFSET_SAMPLES),
            both_since: None,
        }
    }

    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.heard) <= CAPS_FRESH
    }

    /// Whether `caps` heard at `now` continues this peer's clock: the same
    /// sender, not silent for long, its clock not restarted.
    fn continues(&self, caps: &RadioCaps, now: Instant) -> bool {
        self.fresh(now)
            && self.caps.device_id_hash == caps.device_id_hash
            && caps.tsf_us >= self.caps.tsf_us
    }

    fn record(&mut self, caps: RadioCaps, now: Instant) {
        let sample = caps.tsf_us as i64 - slot_clock_us_at(now) as i64;
        if self.offsets.len() == OFFSET_SAMPLES {
            self.offsets.pop_front();
        }
        self.offsets.push_back(sample);
        self.caps = caps;
        self.heard = now;
        if caps.flags & KEYED_BOTH != KEYED_BOTH {
            self.both_since = None;
        } else if self.both_since.is_none() {
            // Date it to when it was sent: a queued frame arrives late.
            let late = Duration::from_micros((self.offset_us() - sample) as u64);
            self.both_since = Some(now.checked_sub(late).unwrap_or(now));
        }
    }

    /// Delay only ever lowers a sample, so the largest is the closest.
    fn offset_us(&self) -> i64 {
        self.offsets.iter().copied().max().unwrap_or(0)
    }
}

#[derive(Debug, Default)]
struct Link {
    peer: Option<Peer>,
    /// When this end first advertised [`KEYED_BOTH`], while it still does.
    both_since: Option<Instant>,
}

impl Link {
    fn fresh_peer(&self, now: Instant) -> Option<&Peer> {
        self.peer.as_ref().filter(|p| p.fresh(now))
    }
}

/// The peer's last verified advertisement, shared between the control-plane
/// listener that hears it and the task that acts on it.
#[derive(Debug)]
pub struct CapsExchange {
    own_hash: [u8; 8],
    link: Mutex<Link>,
    /// This end's keyed hopper is running and will follow the peer.
    keyed_enabled: AtomicBool,
    /// Keyed hopping is moving the radio: the coordinated hop stands down.
    keyed_active: AtomicBool,
}

/// The exchange of this node, identified by its device id.
impl Default for CapsExchange {
    fn default() -> Self {
        Self::new(&ados_protocol::identity::device_id(None))
    }
}

impl CapsExchange {
    pub fn new(device_id: &str) -> Self {
        Self {
            own_hash: device_id_hash(device_id),
            link: Mutex::new(Link::default()),
            keyed_enabled: AtomicBool::new(false),
            keyed_active: AtomicBool::new(false),
        }
    }

    fn link(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// This end's hopper runs: advertise keyed hopping from here on. A node
    /// whose hop set was refused never calls it, so the peer stays home too.
    pub fn enable_keyed(&self) {
        self.keyed_enabled.store(true, Ordering::Relaxed);
    }

    /// Whether keyed hopping is moving the radio now.
    pub fn keyed_active(&self) -> bool {
        self.keyed_active.load(Ordering::Relaxed)
    }

    pub fn set_keyed_active(&self, on: bool) {
        self.keyed_active.store(on, Ordering::Relaxed);
    }

    /// How soon to repeat an advertisement: quickly while keyed hopping is
    /// enabled here and has not started.
    pub fn advert_interval(&self) -> Duration {
        if self.keyed_enabled.load(Ordering::Relaxed) && !self.keyed_active() {
            CAPS_SWITCH_INTERVAL
        } else {
            CAPS_INTERVAL
        }
    }

    /// The keyed-hopping flags of the advertisement this end sends at `now`.
    pub fn keyed_flags(&self, now: Instant) -> u8 {
        if !self.keyed_enabled.load(Ordering::Relaxed) {
            return 0;
        }
        let mut link = self.link();
        let peer_keyed = link
            .fresh_peer(now)
            .is_some_and(|p| p.caps.flags & FLAG_KEYED_HOP != 0);
        if !peer_keyed {
            link.both_since = None;
            return FLAG_KEYED_HOP;
        }
        link.both_since.get_or_insert(now);
        KEYED_BOTH
    }

    /// The first moment both ends had advertised that they run keyed hopping
    /// and hear the other, dated by when the advertisements were sent so both
    /// ends arrive at the same one. `None` while either has not, and again
    /// once the peer goes stale, stops hearing this end or restarts.
    pub fn keyed_ready_at(&self, now: Instant) -> Option<Instant> {
        let link = self.link();
        let peer = link.fresh_peer(now)?.both_since?;
        Some(peer.max(link.both_since?))
    }

    /// This node's sender identity.
    pub fn own_hash(&self) -> [u8; 8] {
        self.own_hash
    }

    /// Record a verified advertisement heard at `now`. A copy of this node's
    /// own frame (a loopback race can deliver it) is dropped: returns `false`.
    pub fn observe(&self, caps: RadioCaps, now: Instant) -> bool {
        if caps.device_id_hash == self.own_hash {
            return false;
        }
        let mut link = self.link();
        let mut peer = link
            .peer
            .take()
            .filter(|p| p.continues(&caps, now))
            .unwrap_or_else(|| Peer::new(caps, now));
        peer.record(caps, now);
        link.peer = Some(peer);
        true
    }

    /// The peer's advertisement if heard within [`CAPS_FRESH`] of `now`.
    pub fn peer_fresh(&self, now: Instant) -> Option<RadioCaps> {
        self.link().fresh_peer(now).map(|p| p.caps)
    }

    /// The peer's slot clock minus ours, while its advertisement is fresh: the
    /// largest of the last [`OFFSET_SAMPLES`] samples, so only the shortest
    /// recent delay (a few milliseconds at most) is left in it.
    pub fn peer_clock_offset_us(&self, now: Instant) -> Option<i64> {
        self.link().fresh_peer(now).map(Peer::offset_us)
    }
}

#[cfg(test)]
#[path = "exchange_tests.rs"]
mod tests;
