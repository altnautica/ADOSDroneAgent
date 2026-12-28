//! What each drone streams while nobody is focused on it.
//!
//! Every drone starts at `fleet.policy.grid_tier`. Two things lower that:
//!
//! * the hotspot it is on: a channel busier than `busy_high_pct` for
//!   [`BUSY_HOLD`] lowers every drone on it one tier, and one quieter than
//!   `busy_low_pct` for [`QUIET_HOLD`] raises them one;
//! * its own link: more than [`RETRY_HIGH_PCT`] of the frames sent to it
//!   needing a retry for [`BUSY_HOLD`] lowers that drone alone, and
//!   [`QUIET_HOLD`] without that raises it one.
//!
//! A hotspot that is still over its limit [`BUSY_HOLD`] after its drones went to
//! the lowest tier is spent ([`Controller::is_spent`]): only fewer drones help it.
//!
//! Lower video can make a hotspot look quiet that has no room for more. So a step
//! up that has to be taken back within [`RELAPSE`] is remembered, and the wait
//! before the next one doubles, up to ten minutes. Until then the hotspot counts
//! as spent too. A try that lasted, or other drones on the hotspot for
//! [`QUIET_HOLD`], starts the waits afresh; for a drone's own link, another
//! hotspot does. The drones of a hotspot step together: one at a time would leave
//! them unequal, take minutes to help a full channel, and still swing where one
//! drone takes much of the airtime.
//!
//! A step starts its timer again, so each further step needs its own full
//! wait. A figure that could not be read starts the timer again too and moves
//! nothing. A drone in focus or with a tier the operator fixed is left as it
//! is.
//!
//! [`Controller`] is the rules, with the clock passed in; [`TierLease`] is what
//! one drone has been told.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use ados_config::fleet_policy::{FleetPolicy, GridTier};
use ados_link_model::encoder::VideoTier;

mod backoff;

pub(crate) use backoff::Backoff;

/// How long a hotspot or a link stays bad before quality drops.
pub const BUSY_HOLD: Duration = Duration::from_secs(5);
/// How long it stays good before quality comes back.
pub const QUIET_HOLD: Duration = Duration::from_secs(30);
/// A step up taken back this soon was one too many.
const RELAPSE: Duration = Duration::from_secs(60);
/// A drone's own link is bad above this share of retries.
pub const RETRY_HIGH_PCT: f64 = 30.0;

/// The lease a drone's tier is held under. A drone that loses its station
/// goes back to its own tier when it runs out.
pub const LEASE_HOLDER: &str = "fleet-gs";
pub const LEASE_TTL: Duration = Duration::from_secs(30);
const LEASE_RENEW: Duration = Duration::from_secs(10);
/// The wait after a drone did not take its tier.
const LEASE_RETRY: Duration = Duration::from_secs(3);

/// One drone as the controller sees it.
#[derive(Debug, Clone, Default)]
pub struct DroneLink {
    pub device_id: String,
    /// The hotspot radio that carries it.
    pub ap_id: Option<String>,
    pub retry_pct: Option<f64>,
}

/// What one reading says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Bad,
    Good,
    /// Between the limits, or not known.
    Neither,
}

/// How many tiers one cause has taken off, and since when it has been bad or
/// good.
#[derive(Debug, Default)]
struct Steps {
    down: usize,
    since: Option<(Verdict, Instant)>,
    /// It stayed bad for a full wait with nothing left to take off.
    spent: bool,
    ups: Backoff,
    /// The next step up has to wait.
    waits: bool,
    /// What the waits were learnt with: the drones on the hotspot, or the hotspot
    /// a drone is on. And since when it is something else.
    with: BTreeSet<String>,
    changed: Option<Instant>,
}

impl Steps {
    fn observe(&mut self, verdict: Verdict, now: Instant, most: usize, with: BTreeSet<String>) {
        self.follow(with, now);
        self.step(verdict, now, most);
        self.waits = self.down > 0 && self.ups.holds(now);
    }

    /// Forget the waits once what they were learnt with has changed for good: a
    /// drone that fades for a moment changes nothing.
    fn follow(&mut self, with: BTreeSet<String>, now: Instant) {
        if with == self.with {
            self.changed = None;
        } else if now.duration_since(*self.changed.get_or_insert(now)) >= QUIET_HOLD {
            self.with = with;
            self.changed = None;
            self.ups = Backoff::default();
        }
    }

    fn step(&mut self, verdict: Verdict, now: Instant, most: usize) {
        self.down = self.down.min(most);
        self.spent &= verdict == Verdict::Bad;
        let since = match self.since {
            Some((held, since)) if held == verdict => since,
            _ => {
                self.since = Some((verdict, now));
                now
            }
        };
        let held = now.duration_since(since);
        match verdict {
            Verdict::Bad if held >= BUSY_HOLD => {
                self.spent = self.down == most;
                self.down = (self.down + 1).min(most);
                self.ups.taken_back(now, RELAPSE);
            }
            Verdict::Good if held >= QUIET_HOLD && self.down > 0 && !self.ups.holds(now) => {
                self.down -= 1;
                self.ups.tries(now);
            }
            _ => return,
        }
        self.since = Some((verdict, now));
    }
}

/// The tier an unfocused drone starts from.
fn base_tier(policy: &FleetPolicy) -> VideoTier {
    match policy.grid_tier {
        GridTier::Thumb => VideoTier::Thumb,
        GridTier::Low => VideoTier::Low,
        GridTier::Grid => VideoTier::Grid,
    }
}

/// The tiers below `base`, from the lowest.
fn below(base: VideoTier) -> usize {
    VideoTier::ALL.iter().take_while(|t| **t < base).count()
}

#[derive(Debug, Default)]
pub struct Controller {
    hotspots: BTreeMap<String, Steps>,
    links: BTreeMap<String, Steps>,
    tiers: BTreeMap<String, VideoTier>,
}

impl Controller {
    /// Whether only fewer drones help hotspot `id`: it is over its limit with
    /// every drone on it at the lowest tier, or its last step up did not last.
    /// Not while its drones have just changed, which may have helped already.
    pub fn is_spent(&self, id: &str) -> bool {
        self.hotspots
            .get(id)
            .is_some_and(|s| s.spent || (s.waits && s.changed.is_none()))
    }

    /// Whether the drones on hotspot `id` send less because of it.
    pub fn is_lowered(&self, id: &str) -> bool {
        self.hotspots.get(id).is_some_and(|s| s.down > 0)
    }

    /// One pass, once a second. `hotspots` is each radio's airtime, `held` the
    /// drones to leave alone (in focus, or fixed by the operator). Answers the
    /// tier of every drone in `drones`.
    pub fn tick(
        &mut self,
        now: Instant,
        policy: &FleetPolicy,
        hotspots: &BTreeMap<String, Option<f64>>,
        drones: &[DroneLink],
        held: &BTreeSet<String>,
    ) -> &BTreeMap<String, VideoTier> {
        let base = base_tier(policy);
        let most = below(base);

        self.hotspots.retain(|id, _| hotspots.contains_key(id));
        for (id, busy) in hotspots {
            let verdict = match busy {
                Some(b) if *b > f64::from(policy.busy_high_pct) => Verdict::Bad,
                Some(b) if *b < f64::from(policy.busy_low_pct) => Verdict::Good,
                _ => Verdict::Neither,
            };
            let on = drones.iter().filter(|d| d.ap_id.as_ref() == Some(id));
            let on = on.map(|d| d.device_id.clone()).collect();
            self.hotspots
                .entry(id.clone())
                .or_default()
                .observe(verdict, now, most, on);
        }

        let known: BTreeSet<&str> = drones.iter().map(|d| d.device_id.as_str()).collect();
        self.links.retain(|id, _| known.contains(id.as_str()));
        self.tiers.retain(|id, _| known.contains(id.as_str()));
        for drone in drones {
            if held.contains(&drone.device_id) {
                self.tiers.entry(drone.device_id.clone()).or_insert(base);
                // Its waits start over when it is handed back.
                if let Some(steps) = self.links.get_mut(&drone.device_id) {
                    steps.since = None;
                }
                continue;
            }
            let verdict = match drone.retry_pct {
                Some(r) if r > RETRY_HIGH_PCT => Verdict::Bad,
                Some(_) => Verdict::Good,
                None => Verdict::Neither,
            };
            let own = self.links.entry(drone.device_id.clone()).or_default();
            own.observe(verdict, now, most, drone.ap_id.iter().cloned().collect());
            let hotspot = drone
                .ap_id
                .as_ref()
                .and_then(|id| self.hotspots.get(id))
                .map_or(0, |steps| steps.down);
            let tier = VideoTier::ALL[most.saturating_sub(own.down + hotspot)];
            self.tiers.insert(drone.device_id.clone(), tier);
        }
        &self.tiers
    }
}

/// What one drone has been told to stream, so it is told again only when that
/// changes or its lease is due.
#[derive(Debug)]
pub struct TierLease {
    /// How long a lease is left before it is sent again.
    renew: Duration,
    /// Whether the drone encodes full quality at all times; unknown until it
    /// has answered once.
    dual: Option<bool>,
    told: Option<(VideoTier, Instant)>,
    failed_at: Option<Instant>,
}

impl Default for TierLease {
    fn default() -> Self {
        Self::renewed_every(LEASE_RENEW)
    }
}

impl TierLease {
    pub fn renewed_every(renew: Duration) -> Self {
        Self {
            renew,
            dual: None,
            told: None,
            failed_at: None,
        }
    }

    /// Whether the drone was given a tier.
    pub fn is_held(&self) -> bool {
        self.told.is_some()
    }

    /// The tier to send now, if one is due. A drone with one encoder has to be
    /// raised to be watched at full quality; one that always encodes both
    /// keeps its small stream as it is.
    pub fn due(&self, unfocused: VideoTier, focused: bool, now: Instant) -> Option<VideoTier> {
        if self
            .failed_at
            .is_some_and(|at| now.duration_since(at) < LEASE_RETRY)
        {
            return None;
        }
        let tier = if focused && self.dual == Some(false) {
            VideoTier::Main
        } else {
            unfocused
        };
        match self.told {
            Some((told, at)) if told == tier && now.duration_since(at) < self.renew => None,
            _ => Some(tier),
        }
    }

    /// The drone took `tier` and said whether it encodes both streams.
    pub fn taken(&mut self, tier: VideoTier, dual: Option<bool>, now: Instant) {
        *self = Self {
            renew: self.renew,
            dual: dual.or(self.dual),
            told: Some((tier, now)),
            failed_at: None,
        };
    }

    /// The drone did not answer or refused.
    pub fn failed(&mut self, now: Instant) {
        self.failed_at = Some(now);
    }
}

#[cfg(test)]
#[path = "gs_fleet_quality/swing_tests.rs"]
mod swing_tests;
#[cfg(test)]
#[path = "gs_fleet_quality/tests.rs"]
mod tests;
