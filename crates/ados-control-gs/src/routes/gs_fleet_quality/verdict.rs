//! Whether a link or an access point is bad or good now.
//!
//! On its own hotspot this station reads the radio: how busy the channel is
//! ([`hotspot`]) and how many frames to a drone needed a retry ([`on_hotspot`]).
//!
//! It has no radio on the operator's router. A drone there is judged by how it
//! answers this station's status polls and by the age of its picture
//! ([`on_router`]), and an access point by how many of its drones are bad
//! ([`access_points`]).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ados_config::fleet_policy::FleetPolicy;
use ados_link_model::encoder::VideoTier;

use super::{DroneLink, Polls};

/// A hotspot drone's own link is bad above this share of retries.
pub const RETRY_HIGH_PCT: f64 = 30.0;

/// A router drone is bad when its median round trip is longer than this.
pub const ROUND_TRIP_SLOW: Duration = Duration::from_millis(300);
/// It can only be good when its median round trip is shorter than this.
pub const ROUND_TRIP_QUICK: Duration = Duration::from_millis(100);
/// It is bad when its picture has stood still for longer than this.
pub const PICTURE_STALLED: Duration = Duration::from_millis(1500);
/// It can only be good when its picture is newer than this.
pub const PICTURE_FRESH: Duration = Duration::from_millis(500);
/// A poll sent longer ago than this says nothing about now. Five lost ones in a
/// row take 12.5 s.
const POLLS_COUNT_FOR: Duration = Duration::from_secs(15);

/// The fewest bad drones that make an access point bad.
const AP_BAD_DRONES: usize = 2;
/// And they are at least one in this many of its drones.
const AP_BAD_ONE_IN: usize = 3;

/// What one reading says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verdict {
    Bad,
    /// Bad on an access point that is bad itself. That one lowers all its drones,
    /// so this drone takes no step of its own meanwhile.
    Shared,
    Good,
    /// Between the limits, or not known.
    #[default]
    Neither,
}

/// A hotspot by the share of time its channel is busy.
pub fn hotspot(busy_pct: Option<f64>, policy: &FleetPolicy) -> Verdict {
    match busy_pct {
        Some(b) if b > f64::from(policy.busy_high_pct) => Verdict::Bad,
        Some(b) if b < f64::from(policy.busy_low_pct) => Verdict::Good,
        _ => Verdict::Neither,
    }
}

/// A hotspot drone by the share of frames to it that needed a retry.
pub fn on_hotspot(retry_pct: Option<f64>) -> Verdict {
    match retry_pct {
        Some(r) if r > RETRY_HIGH_PCT => Verdict::Bad,
        Some(_) => Verdict::Good,
        None => Verdict::Neither,
    }
}

/// A drone that joined over the operator's router. `sends` is the tier its video
/// is to come at over Wi-Fi, `None` while the radio carries it. What happened
/// before `from` does not count
/// ([`Controller::counts_from`](super::Controller::counts_from)).
///
/// The picture counts only above `thumb`, which has one frame a second. No age
/// means that no stream is coming, as from a drone without a camera: then the
/// polls alone decide.
pub fn on_router(
    polls: &Polls,
    from: Option<Instant>,
    now: Instant,
    sends: Option<VideoTier>,
    last_frame_age_ms: Option<u64>,
) -> Verdict {
    let from = from.max(now.checked_sub(POLLS_COUNT_FOR));
    let picture = last_frame_age_ms
        .filter(|_| sends.is_some_and(|t| t > VideoTier::Thumb))
        .map(Duration::from_millis);
    let counts = from.map_or(Duration::MAX, |from| now.saturating_duration_since(from));
    let round_trip = polls.round_trip(from);
    if polls.any_lost(from)
        || round_trip.is_some_and(|t| t > ROUND_TRIP_SLOW)
        || picture.is_some_and(|age| age.min(counts) > PICTURE_STALLED)
    {
        Verdict::Bad
    } else if round_trip.is_some_and(|t| t < ROUND_TRIP_QUICK)
        && picture.is_none_or(|age| age < PICTURE_FRESH)
    {
        Verdict::Good
    } else {
        Verdict::Neither
    }
}

/// The id of the router's access point `bssid`.
pub fn router_ap_id(bssid: &str) -> String {
    format!("router-{}", bssid.replace(':', "").to_ascii_lowercase())
}

/// The router's access points by the verdicts of `drones`, which all joined over
/// it. While one is bad, it answers for its drones and theirs are put aside. One
/// whose drones are all silent is not judged, and keeps what it has taken off.
pub fn access_points(drones: &mut [DroneLink]) -> BTreeMap<String, Verdict> {
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for drone in drones.iter() {
        if let Some(id) = &drone.ap_id {
            let (bad, all) = counts.entry(id.clone()).or_default();
            *bad += usize::from(!drone.silent && drone.verdict == Verdict::Bad);
            *all += usize::from(!drone.silent);
        }
    }
    let judge = |(bad, all)| match (bad, all) {
        (_, 0) => Verdict::Neither,
        (0, _) => Verdict::Good,
        _ if bad >= AP_BAD_DRONES && bad * AP_BAD_ONE_IN >= all => Verdict::Bad,
        _ => Verdict::Neither,
    };
    let aps: BTreeMap<String, Verdict> = counts
        .into_iter()
        .map(|(id, count)| (id, judge(count)))
        .collect();
    for drone in drones {
        let ap = drone.ap_id.as_ref().and_then(|id| aps.get(id));
        if ap == Some(&Verdict::Bad) {
            drone.verdict = match drone.verdict {
                Verdict::Bad => Verdict::Shared,
                _ => Verdict::Neither,
            };
        }
    }
    aps
}
