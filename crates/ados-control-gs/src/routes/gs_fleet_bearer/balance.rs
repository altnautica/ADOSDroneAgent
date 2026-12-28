//! Moving drones for the sake of the airtime.
//!
//! Video gets smaller first ([`gs_fleet_quality`](crate::routes::gs_fleet_quality)).
//! Only a hotspot that is still over its limit with nothing left to lower hands
//! drones to the radio: the ones it hears weakest, which take the most airtime
//! for what they send. They come back once the hotspot has been quiet at full
//! quality for [`QUIET_HOLD`]. When one has to go again within [`RELAPSE`] of a
//! return, the wait before the next return doubles.
//!
//! With several radio groups the drones are spread over them ahead of need, so
//! that every channel can carry its drones when Wi-Fi goes: every drone pairs on
//! the first group, and moving two dozen of them off a full channel would be too
//! late. That is done on the ground. In flight a group is changed only to
//! relieve a channel that is over its budget.
//!
//! A move is made only when the channel a drone moves to is over [`MIN_GAIN`]
//! less busy, with the drone on it, than the one it leaves; one drone at a time,
//! [`BETWEEN_MOVES`] apart; and never a drone in focus or one whose flight phase
//! does not allow it ([`Phase::may_move`]). A change of group takes seconds, so a
//! drone that is to be carried in another one goes there first, while Wi-Fi
//! still carries it, and is looked at again before it leaves Wi-Fi.
//!
//! The clock is passed in.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ados_link_model::airtime::GROUP_BUDGET_PCT;
use ados_link_model::fleet_members::Bearer;
use ados_link_model::link_choice::BETWEEN_MOVES;

use super::phase::Phase;
use crate::routes::gs_fleet_quality::{Backoff, QUIET_HOLD};

/// How much less busy a drone's channel has to be after a move, in percent.
pub const MIN_GAIN: f64 = 10.0;
/// A hotspot that is spent this soon after a drone came back had no room for it.
/// Before that shows, video is lowered and once raised again.
const RELAPSE: Duration = Duration::from_secs(300);
/// How long a drone that refused to change group is left alone. A drone that
/// flies in a swarm refuses for as long as it does.
const REFUSED_FOR: Duration = Duration::from_secs(300);

/// One hotspot radio.
#[derive(Debug, Clone, Default)]
pub struct Hotspot {
    pub id: String,
    pub busy_pct: Option<f64>,
    /// Lower video does not help it any more.
    pub spent: bool,
    /// Under the limit where quality comes back, and all of it is back.
    pub quiet: bool,
}

/// One running radio group.
#[derive(Debug, Clone, Default)]
pub struct Group {
    pub id: String,
    /// What its drones take now, percent.
    pub load: f64,
    /// What they would take if the radio carried all of them.
    pub without_wifi: f64,
}

/// One drone.
#[derive(Debug, Clone, Default)]
pub struct Drone {
    pub device_id: String,
    pub slot: u8,
    pub bearer: Bearer,
    /// The hotspot it is on, also when the radio carries it.
    pub ap: Option<String>,
    pub signal_dbm: Option<i32>,
    pub group: String,
    pub focus: bool,
    pub phase: Option<Phase>,
    /// The radio hears it.
    pub on_radio: bool,
    /// It was moved off its hotspot to make room.
    pub parked: bool,
    /// Its last move is long enough ago.
    pub rested: bool,
    /// What it takes on a radio channel for `thumb` and for `low`, percent.
    pub thumb_pct: f64,
    pub low_pct: f64,
}

/// What to do with one drone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// Carry it on the radio, to make room on hotspot `ap`.
    ToRadio {
        device_id: String,
        ap: String,
    },
    ToWifi {
        device_id: String,
    },
    Regroup {
        device_id: String,
        group: String,
    },
}

/// Decides one move at a time.
#[derive(Debug, Default)]
pub struct Balancer {
    /// When the last move was made.
    last: Option<Instant>,
    /// A drone is changing group.
    regrouping: bool,
    /// Since when each hotspot has been quiet.
    quiet: BTreeMap<String, Instant>,
    refused: BTreeMap<String, Instant>,
    /// The returns to each hotspot.
    returns: BTreeMap<String, Backoff>,
}

impl Balancer {
    /// One pass: the next move, if one is due and worth it.
    pub fn next(
        &mut self,
        now: Instant,
        hotspots: &[Hotspot],
        groups: &[Group],
        drones: &[Drone],
    ) -> Option<Order> {
        let is_quiet = |id: &String| hotspots.iter().any(|h| h.id == *id && h.quiet);
        self.quiet.retain(|id, _| is_quiet(id));
        for h in hotspots.iter().filter(|h| h.quiet) {
            self.quiet.entry(h.id.clone()).or_insert(now);
        }
        self.refused
            .retain(|_, at| now.duration_since(*at) < REFUSED_FOR);
        let rested = |at| now.duration_since(at) >= BETWEEN_MOVES;
        if self.regrouping || !self.last.is_none_or(rested) {
            return None;
        }
        let may_move: Vec<&Drone> = drones
            .iter()
            .filter(|d| !d.focus && d.rested && Phase::may_move(d.phase))
            .collect();
        let order = self
            .off_a_spent_hotspot(hotspots, groups, &may_move)
            .or_else(|| self.back_to_a_quiet_hotspot(now, &may_move))
            .or_else(|| self.to_a_freer_group(groups, &may_move))?;
        match &order {
            Order::ToRadio { ap, .. } => {
                let returns = self.returns.entry(ap.clone()).or_default();
                returns.taken_back(now, RELAPSE);
            }
            Order::ToWifi { device_id } => {
                let drone = drones.iter().find(|d| d.device_id == *device_id);
                if let Some(ap) = drone.and_then(|d| d.ap.clone()) {
                    self.returns.entry(ap).or_default().tries(now);
                }
            }
            Order::Regroup { .. } => {}
        }
        self.last = Some(now);
        self.regrouping = matches!(order, Order::Regroup { .. });
        Some(order)
    }

    /// The change of group asked for `device_id` is over.
    pub fn regrouped(&mut self, device_id: &str, moved: bool, now: Instant) {
        self.regrouping = false;
        self.last = Some(now);
        if !moved {
            self.refused.insert(device_id.to_string(), now);
        }
    }

    /// The group with the most free airtime once `drone` sends `low` there, how
    /// busy it would be, and whether that is within its budget.
    fn freest<'a>(&self, groups: &'a [Group], drone: &Drone) -> Option<(&'a Group, f64)> {
        // One that will not change group can only be carried by its own.
        let stays = self.refused.contains_key(&drone.device_id);
        groups
            .iter()
            .filter(|g| !stays || g.id == drone.group)
            .map(|g| {
                let already = if g.id == drone.group {
                    drone.thumb_pct
                } else {
                    0.0
                };
                (g, g.load - already + drone.low_pct)
            })
            .filter(|(_, after)| *after <= GROUP_BUDGET_PCT)
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    fn off_a_spent_hotspot(
        &self,
        hotspots: &[Hotspot],
        groups: &[Group],
        drones: &[&Drone],
    ) -> Option<Order> {
        for hotspot in hotspots.iter().filter(|h| h.spent) {
            let Some(busy) = hotspot.busy_pct else {
                continue;
            };
            let mut here: Vec<&&Drone> = drones
                .iter()
                .filter(|d| d.bearer == Bearer::Wifi && d.on_radio)
                .filter(|d| d.ap.as_ref() == Some(&hotspot.id))
                .collect();
            // An unknown signal is not a weak one.
            here.sort_by_key(|d| (d.signal_dbm.unwrap_or(i32::MAX), d.slot));
            for drone in here {
                let Some((group, after)) = self.freest(groups, drone) else {
                    continue;
                };
                if busy - after > MIN_GAIN {
                    return Some(match group.id == drone.group {
                        true => Order::ToRadio {
                            device_id: drone.device_id.clone(),
                            ap: hotspot.id.clone(),
                        },
                        false => regroup(drone, group),
                    });
                }
            }
        }
        None
    }

    fn back_to_a_quiet_hotspot(&self, now: Instant, drones: &[&Drone]) -> Option<Order> {
        let has_room = |ap: &String| {
            let since = self.quiet.get(ap);
            let waits = self.returns.get(ap).is_some_and(|r| r.holds(now));
            !waits && since.is_some_and(|at| now.duration_since(*at) >= QUIET_HOLD)
        };
        drones
            .iter()
            .filter(|d| d.parked && d.ap.as_ref().is_some_and(has_room))
            .max_by_key(|d| d.signal_dbm.unwrap_or(i32::MIN))
            .map(|d| Order::ToWifi {
                device_id: d.device_id.clone(),
            })
    }

    fn to_a_freer_group(&self, groups: &[Group], drones: &[&Drone]) -> Option<Order> {
        let willing = |d: &&&Drone, from: &Group| {
            d.group == from.id && d.on_radio && !self.refused.contains_key(&d.device_id)
        };
        // Relief for a channel that is over its budget now.
        let fullest = groups.iter().max_by(|a, b| a.load.total_cmp(&b.load))?;
        if fullest.load > GROUP_BUDGET_PCT {
            let flying = drones
                .iter()
                .filter(|d| willing(d, fullest) && d.bearer == Bearer::Rtl);
            for drone in flying {
                let Some((to, after)) = self.freest(groups, drone) else {
                    continue;
                };
                if to.id != fullest.id && fullest.load - after > MIN_GAIN {
                    return Some(regroup(drone, to));
                }
            }
        }
        // Spread ahead of need, on the ground.
        let load = |g: &Group| g.without_wifi;
        let from = groups.iter().max_by(|a, b| load(a).total_cmp(&load(b)))?;
        let to = groups.iter().min_by(|a, b| load(a).total_cmp(&load(b)))?;
        drones
            .iter()
            .filter(|d| willing(d, from) && d.phase == Some(Phase::Ground))
            .find(|d| from.id != to.id && load(from) - (load(to) + d.low_pct) > MIN_GAIN)
            .map(|d| regroup(d, to))
    }
}

fn regroup(drone: &Drone, to: &Group) -> Order {
    Order::Regroup {
        device_id: drone.device_id.clone(),
        group: to.id.clone(),
    }
}

#[cfg(test)]
#[path = "balance_tests.rs"]
mod tests;
