//! What each drone sends on its long-range channel, within the channel's budget.
//!
//! Every drone keeps a proof of life on the radio (`thumb`), so the lane is warm
//! when Wi-Fi goes. One the radio carries sends `low`, and `main` in focus. Each
//! step up is taken only while the group stays within
//! [`GROUP_BUDGET_PCT`](ados_link_model::airtime::GROUP_BUDGET_PCT): a channel
//! that is full delays the commands on it too.
//!
//! The room goes, in this order, to a drone that already sends full quality and
//! is still watched, to `low` for every other drone in slot order, and to one
//! that wants full quality. Asking for full quality therefore never takes the
//! picture of another drone away.

use std::collections::{BTreeMap, BTreeSet};

use ados_link_model::airtime::{drone_share_pct, GROUP_BUDGET_PCT, TELEMETRY_AIR_KBPS};
use ados_link_model::config::WfbConfig;
use ados_link_model::encoder::VideoTier;
use ados_link_model::hop::caps::LinkPhy;
use ados_link_model::mcs::phy_mbps;

/// What a tier costs on this station's radio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cost {
    fec: (u8, u8),
    /// The rate of a drone whose own was not measured yet.
    mcs: u8,
}

impl Cost {
    pub fn of(radio: &WfbConfig) -> Self {
        Self {
            fec: (radio.fec_k, radio.fec_n),
            mcs: radio.mcs_index,
        }
    }

    /// The share of its channel a drone at `mcs` takes to send `tier`, percent.
    pub fn share(&self, tier: VideoTier, mcs: Option<u8>) -> f64 {
        let rate = phy_mbps(mcs.unwrap_or(self.mcs), &LinkPhy::BASELINE).unwrap_or_default();
        let kbps = tier.settings().bitrate_kbps;
        drone_share_pct(kbps, self.fec, TELEMETRY_AIR_KBPS, rate)
    }
}

impl Default for Cost {
    fn default() -> Self {
        Self::of(&WfbConfig::default())
    }
}

/// One drone on the radio, whichever link carries it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RadioDrone {
    pub device_id: String,
    /// The radio group it is on.
    pub group: String,
    /// The rate it was last received at.
    pub mcs: Option<u8>,
    /// The radio carries it now.
    pub carried: bool,
    /// The tier an operator fixed for it.
    pub fixed: Option<VideoTier>,
    /// What it said its radio sends. One with a single encoder sends on the
    /// radio what its Wi-Fi viewers get.
    pub says: Option<VideoTier>,
}

/// The tiers of every drone in `drones`, which are in slot order. `before` is
/// the plan in force.
pub fn plan(
    drones: &[RadioDrone],
    focused: &BTreeSet<String>,
    before: &BTreeMap<String, VideoTier>,
    cost: &Cost,
) -> BTreeMap<String, VideoTier> {
    let mut tiers: BTreeMap<String, VideoTier> = drones
        .iter()
        .map(|d| (d.device_id.clone(), VideoTier::Thumb))
        .collect();
    // A station with one drone shows it in full: there is nobody to share with.
    let watched = |d: &RadioDrone| focused.contains(&d.device_id) || drones.len() == 1;
    let groups: BTreeSet<&str> = drones.iter().map(|d| d.group.as_str()).collect();
    for group in groups {
        let here = || drones.iter().filter(|d| d.group == group);
        let mut used: f64 = here().map(|d| idle_share(d, cost)).sum();
        let mut raise = |d: &RadioDrone, to: VideoTier| {
            let tier = tiers.entry(d.device_id.clone()).or_default();
            let more = cost.share(to, d.mcs) - cost.share(*tier, d.mcs);
            if to > *tier && used + more <= GROUP_BUDGET_PCT {
                used += more;
                *tier = to;
            }
        };
        let carried = || here().filter(|d| d.carried);
        let had = |d: &&RadioDrone| before.get(&d.device_id) == Some(&VideoTier::Main);
        for d in carried().filter(|d| watched(d)).filter(had) {
            raise(d, VideoTier::Main);
        }
        for d in carried() {
            raise(d, d.fixed.unwrap_or(VideoTier::Low).min(VideoTier::Low));
        }
        for d in carried().filter(|d| watched(d)) {
            raise(d, VideoTier::Main);
        }
    }
    tiers
}

/// What a drone takes before it is given anything.
fn idle_share(drone: &RadioDrone, cost: &Cost) -> f64 {
    let tier = match drone.says {
        Some(says) if !drone.carried => says,
        _ => VideoTier::Thumb,
    };
    cost.share(tier, drone.mcs)
}

/// How much of `group`'s channel the drones take at `tiers`, percent.
pub fn load(
    group: &str,
    drones: &[RadioDrone],
    tiers: &BTreeMap<String, VideoTier>,
    cost: &Cost,
) -> f64 {
    let here = drones.iter().filter(|d| d.group == group);
    here.map(|d| match tiers.get(&d.device_id) {
        Some(tier) if d.carried => cost.share(*tier, d.mcs),
        _ => idle_share(d, cost),
    })
    .sum()
}

/// How much of `group`'s channel its drones would take if the radio carried all
/// of them.
pub fn load_without_wifi(group: &str, drones: &[RadioDrone], cost: &Cost) -> f64 {
    let here = drones.iter().filter(|d| d.group == group);
    here.map(|d| cost.share(VideoTier::Low, d.mcs)).sum()
}

#[cfg(test)]
#[path = "air_tests.rs"]
mod tests;
