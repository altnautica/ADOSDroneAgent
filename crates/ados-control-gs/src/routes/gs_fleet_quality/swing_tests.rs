//! Airtime that follows from what the drones send.

use super::VideoTier::{Grid, Low, Thumb};
use super::*;
use crate::routes::gs_fleet_bearer::balance::{Balancer, Drone, Group, Hotspot, Order};
use crate::routes::gs_fleet_bearer::phase::Phase;
use ados_link_model::fleet_members::Bearer;

/// Drones on hotspot `a` that each take a fixed share of its airtime per tier.
struct Air {
    controller: Controller,
    policy: FleetPolicy,
    start: Instant,
    second: u64,
    on: Vec<String>,
    /// Percent per drone at `thumb`, `low` and `grid`.
    costs: [f64; 3],
    busy: f64,
    tier: VideoTier,
    /// The seconds at which the drones changed tier, and to which.
    changes: Vec<(u64, VideoTier)>,
}

impl Air {
    fn new(drones: usize, costs: [f64; 3]) -> Self {
        Self {
            controller: Controller::default(),
            policy: FleetPolicy::default(),
            start: Instant::now(),
            second: 0,
            on: (1..=drones).map(|n| format!("d{n:02}")).collect(),
            costs,
            busy: 0.0,
            tier: Grid,
            changes: Vec::new(),
        }
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_secs(self.second)
    }

    fn step(&mut self) {
        let at = [Thumb, Low, Grid]
            .iter()
            .position(|t| *t == self.tier)
            .unwrap();
        self.busy = self.costs[at] * self.on.len() as f64;
        let drones: Vec<DroneLink> = self
            .on
            .iter()
            .map(|id| DroneLink {
                device_id: id.clone(),
                ap_id: Some("a".into()),
                verdict: verdict::on_hotspot(Some(1.0)),
                ..Default::default()
            })
            .collect();
        let airtime = verdict::hotspot(Some(self.busy), &self.policy);
        let hotspots = BTreeMap::from([("a".to_string(), airtime)]);
        let now = self.now();
        let held = BTreeSet::new();
        let tiers = self
            .controller
            .tick(now, &self.policy, &hotspots, &drones, &held);
        let tier = tiers[&self.on[0]];
        assert!(tiers.values().all(|t| *t == tier));
        if tier != self.tier {
            self.changes.push((self.second, tier));
            self.tier = tier;
        }
        self.second += 1;
    }

    fn run(&mut self, seconds: u64) {
        (0..seconds).for_each(|_| self.step());
    }
}

/// With twelve drones 72 % at `low` and 36 % at `thumb`: over the one limit or
/// under the other, whatever they send.
const SWINGS: [f64; 3] = [3.0, 6.0, 8.0];

#[test]
fn a_step_up_that_does_not_last_is_tried_ever_more_rarely() {
    let mut a = Air::new(12, SWINGS);
    a.run(3600);
    let ups: Vec<u64> = a
        .changes
        .windows(2)
        .filter(|w| w[1].1 > w[0].1)
        .map(|w| w[1].0)
        .collect();
    let gaps: Vec<u64> = ups.windows(2).map(|w| w[1] - w[0]).collect();
    // The wait, and the six seconds or so each try lasts.
    for (gap, wait) in gaps.iter().zip([60, 120, 240, 480, 600, 600]) {
        assert!((wait..=wait + 10).contains(gap), "{gaps:?}");
    }
    assert!(gaps.len() >= 5, "{gaps:?}");
    assert_eq!(a.tier, Thumb);
}

#[test]
fn a_real_improvement_is_taken_and_a_lasting_one_clears_the_waits() {
    let mut a = Air::new(12, SWINGS);
    a.run(300);
    // Something else leaves the channel.
    a.costs = [1.0, 2.0, 3.0];
    a.run(600);
    assert_eq!(a.tier, Grid);
    let settled = a.changes.len();
    a.run(1200);
    assert_eq!(a.changes.len(), settled);
    // Busy again: the first way back needs no more than the plain wait.
    a.costs = [3.0, 6.0, 6.5];
    a.run(15);
    assert_eq!(a.tier, Thumb);
    a.changes.clear();
    a.run(35);
    assert_eq!(a.changes[0].1, Low);
}

#[test]
fn other_drones_clear_the_waits_and_a_short_fade_does_not() {
    let mut a = Air::new(12, SWINGS);
    a.run(300);
    assert!(a.controller.is_spent("a"));
    let gone = a.on.pop().unwrap();
    a.changes.clear();
    a.run(20);
    assert!(!a.controller.is_spent("a"), "it may have helped already");
    a.on.push(gone);
    a.run(5);
    assert!(a.changes.is_empty() && a.controller.is_spent("a"));
    // Two leave for good: 60 % at `low` stays.
    a.on.truncate(10);
    a.run(40);
    assert_eq!((a.changes.len(), a.tier), (1, Low), "{:?}", a.changes);
    a.run(600);
    assert_eq!(a.changes.len(), 1);
    assert!(!a.controller.is_spent("a"));
}

#[test]
fn a_weak_link_of_its_own_is_raised_ever_more_rarely_too() {
    let mut c = Controller::default();
    let start = Instant::now();
    let (mut tier, mut ups) = (Grid, Vec::new());
    for second in 0..3600u64 {
        let drone = DroneLink {
            device_id: "d1".into(),
            ap_id: Some("a".into()),
            // Too much for it at `grid`, fine below.
            verdict: verdict::on_hotspot(Some(if tier == Grid { 50.0 } else { 5.0 })),
            ..Default::default()
        };
        let now = start + Duration::from_secs(second);
        let policy = FleetPolicy::default();
        let airtime = verdict::hotspot(Some(20.0), &policy);
        let hotspots = BTreeMap::from([("a".to_string(), airtime)]);
        let next = c.tick(now, &policy, &hotspots, &[drone], &BTreeSet::new())["d1"];
        if next > tier {
            ups.push(second);
        }
        tier = next;
    }
    assert!((6..=10).contains(&ups.len()), "{ups:?}");
    let last = ups.windows(2).last().unwrap();
    assert!(last[1] - last[0] >= 600, "{ups:?}");
}

/// The balancer beside the controller, over one radio group with room. The
/// orders it gave, and when.
fn fly(a: &mut Air, parked: &mut Vec<String>, seconds: u64) -> Vec<(u64, Order)> {
    let mut balancer = Balancer::default();
    let mut orders = Vec::new();
    for _ in 0..seconds {
        a.step();
        let hotspot = Hotspot {
            id: "a".into(),
            busy_pct: Some(a.busy),
            spent: a.controller.is_spent("a"),
            quiet: a.busy < 50.0 && !a.controller.is_lowered("a"),
        };
        let drone = |id: &String, parked: bool| Drone {
            device_id: id.clone(),
            bearer: if parked { Bearer::Rtl } else { Bearer::Wifi },
            ap: Some("a".into()),
            group: "g1".into(),
            phase: Some(Phase::Steady),
            on_radio: true,
            parked,
            rested: true,
            thumb_pct: 1.0,
            low_pct: 3.0,
            ..Default::default()
        };
        let on = a.on.iter().map(|id| drone(id, false));
        let drones: Vec<Drone> = on.chain(parked.iter().map(|id| drone(id, true))).collect();
        let group = Group {
            id: "g1".into(),
            load: 12.0,
            without_wifi: 0.0,
        };
        let now = a.now();
        let Some(order) = balancer.next(now, &[hotspot], &[group], &drones) else {
            continue;
        };
        match &order {
            Order::ToRadio { device_id, .. } => {
                a.on.retain(|id| id != device_id);
                parked.push(device_id.clone());
            }
            Order::ToWifi { device_id } => {
                parked.retain(|id| id != device_id);
                a.on.push(device_id.clone());
            }
            Order::Regroup { .. } => panic!("there is one group"),
        }
        orders.push((a.second, order));
    }
    orders
}

#[test]
fn the_balancer_relieves_a_hotspot_whose_step_up_did_not_last() {
    let mut a = Air::new(12, SWINGS);
    let mut parked = Vec::new();
    let orders = fly(&mut a, &mut parked, 1800);
    let (first, _) = &orders[0];
    assert!(*first < 90, "within the first wait: {orders:?}");
    // 66 % at `low` with eleven: one was enough.
    assert_eq!((orders.len(), parked.len()), (1, 1), "{orders:?}");
    assert_eq!(a.tier, Low);
}

#[test]
fn a_drone_the_hotspot_has_no_room_for_comes_back_ever_more_rarely() {
    // Three swing between `thumb` and `low`; two are quiet at the best tier.
    let mut a = Air::new(3, [10.0, 23.5, 24.0]);
    let mut parked = Vec::new();
    let orders = fly(&mut a, &mut parked, 7200);
    let back: Vec<u64> = orders
        .iter()
        .filter(|(_, order)| matches!(order, Order::ToWifi { .. }))
        .map(|(at, _)| *at)
        .collect();
    assert!((3..=14).contains(&back.len()), "{back:?}");
    let last = back.windows(2).last().unwrap();
    assert!(last[1] - last[0] >= 600, "{back:?}");
}
