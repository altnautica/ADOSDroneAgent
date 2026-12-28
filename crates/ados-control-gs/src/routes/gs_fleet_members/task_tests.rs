//! Passes over drones on the hotspot and on the operator's router, polled as their
//! tasks do it.

use ados_link_model::fleet_members::{
    FleetMember, FleetMembers, HotspotView, RadioGroupView, RouterApView, RouterView,
};
use VideoTier::{Grid, Low, Thumb};

use super::super::poll::WifiSaid;
use super::super::router::Track;
use super::super::tests::member_on;
use super::*;
use crate::routes::gs_fleet_bearer::phase::Phase;
use crate::routes::gs_fleet_bearer::Reading;
use crate::routes::gs_fleet_quality::verdict::router_ap_id;

/// The poll task's times, in milliseconds.
const EVERY: u64 = 1000;
const TIMEOUT: u64 = 2500;
/// How often the simulation looks.
const TICK: u64 = 50;

/// One poll on its way: when it was sent, when it is over and whether it was
/// answered then.
type Poll = (u64, u64, bool);

struct Flyer {
    id: String,
    /// The router's access point it is on; `None` on hotspot `a`.
    ap: Option<usize>,
    track: Track,
    poll: Option<Poll>,
    next: u64,
    heard: Option<u64>,
    /// What it sends: its tier, a second late.
    sends: VideoTier,
}

/// What decides how a poll goes.
struct Ask {
    /// The number of the drone.
    drone: usize,
    ap: usize,
    /// When it is sent.
    at: u64,
    /// What the drones on its access point send, in percent of the channel.
    load: f64,
}

struct Bench {
    controller: Controller,
    control: FleetControl,
    drones: Vec<Flyer>,
    start: Instant,
    /// Milliseconds since `start`; a pass each full second.
    ms: u64,
    busy_pct: f64,
    router: RouterView,
    order: Option<Order>,
}

fn bssid(ap: usize) -> String {
    format!("02:00:00:00:01:{ap:02}")
}

impl Bench {
    /// One drone for each of `aps`, all carried by Wi-Fi and heard on the radio.
    fn new(aps: impl IntoIterator<Item = Option<usize>>) -> Self {
        let control = FleetControl::default();
        let start = Instant::now();
        let heard = Reading {
            router: None,
            answered: Some(Duration::ZERO),
            on_radio: true,
        };
        let drones: Vec<Flyer> = (0u64..)
            .zip(aps)
            .map(|(n, ap)| Flyer {
                id: format!("drone-{n:04}"),
                ap,
                track: Track::default(),
                poll: None,
                // They were not all started at once.
                next: n * 137 % EVERY,
                heard: None,
                sends: Grid,
            })
            .collect();
        for drone in &drones {
            control.bearers.lock().decide(start, &drone.id, &heard);
        }
        let radio = drones.iter().map(|d| RadioDrone {
            device_id: d.id.clone(),
            group: "g1".into(),
            ..Default::default()
        });
        control.set_radio(radio.collect(), Cost::default());
        Self {
            controller: Controller::default(),
            control,
            drones,
            start,
            ms: 0,
            busy_pct: 20.0,
            router: RouterView::default(),
            order: None,
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }

    fn load(&self, ap: usize) -> f64 {
        let here = self.drones.iter().filter(|d| d.ap == Some(ap));
        here.map(|d| match d.sends {
            Thumb => 2.0,
            Low => 5.0,
            Grid | VideoTier::Main => 8.0,
        })
        .sum()
    }

    /// Have the polls that are over end and those that are due go out. `answers`
    /// says after how many milliseconds one is answered, `None` for never.
    fn poll(&mut self, answers: &dyn Fn(&Ask) -> Option<u64>) {
        let loads = [self.load(0), self.load(1)];
        let (start, now) = (self.start, self.ms);
        let at = |ms| start + Duration::from_millis(ms);
        for (n, drone) in self.drones.iter_mut().enumerate() {
            let Some(ap) = drone.ap else {
                continue;
            };
            if let Some((sent, over, answered)) = drone.poll.filter(|p| p.1 <= now) {
                drone.poll = None;
                drone.next = over.max(sent + EVERY);
                if answered {
                    let said = WifiSaid {
                        bssid: Some(bssid(ap)),
                        ..Default::default()
                    };
                    drone.track.answered(at(sent), at(over), &said);
                    drone.heard = Some(over);
                } else {
                    drone.track.lost(at(sent));
                }
            }
            if drone.poll.is_none() && drone.next <= now {
                let load = loads[ap];
                let after = answers(&Ask {
                    drone: n,
                    ap,
                    at: now,
                    load,
                });
                let after = after.filter(|ms| *ms < TIMEOUT);
                let over = now + after.unwrap_or(TIMEOUT);
                drone.poll = Some((now, over, after.is_some()));
            }
        }
    }

    fn pass(&mut self) {
        let member = |drone: &Flyer| FleetMember {
            ap_id: drone.ap.is_none().then(|| "a".to_string()),
            // The hotspot's own drones hear it far better.
            signal_dbm: Some(if drone.ap.is_none() { -50 } else { -90 }),
            retry_pct: Some(1.0),
            group: Some("g1".into()),
            via_router: drone.ap.is_some(),
            ..member_on(&drone.id, Bearer::Wifi)
        };
        let link = |drone: &Flyer| {
            drone.ap?;
            Some(OnRouter {
                track: drone.track.clone(),
                answers: drone.heard.is_some_and(|at| self.ms - at < 5000),
            })
        };
        let aps = [0, 1].map(|ap| RouterApView {
            id: router_ap_id(&bssid(ap)),
            bssid: bssid(ap),
            ..Default::default()
        });
        let mut measured = Composed {
            doc: FleetMembers {
                hotspots: vec![HotspotView {
                    id: "a".into(),
                    busy_pct: Some(self.busy_pct),
                    ..Default::default()
                }],
                members: self.drones.iter().map(member).collect(),
                radio_groups: vec![RadioGroupView {
                    id: "g1".into(),
                    ..Default::default()
                }],
                router: Some(RouterView {
                    aps: aps.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            by_radio: Vec::new(),
            phases: vec![Some(Phase::Ground); self.drones.len()],
            on_router: self.drones.iter().map(link).collect(),
        };
        let now = self.at(self.ms);
        let policy = FleetPolicy::default();
        for (drone, tier) in self.drones.iter_mut().zip(tiers(&self.control)) {
            drone.sends = tier.1;
        }
        let (controller, control) = (&mut self.controller, &self.control);
        decide_tiers(controller, control, &policy, &mut measured, now);
        self.order = balance(controller, control, &policy, &measured, now);
        self.router = measured.doc.router.unwrap();
    }

    /// Go on until the next pass is done.
    fn step(&mut self, answers: &dyn Fn(&Ask) -> Option<u64>) {
        loop {
            self.poll(answers);
            let passed = self.ms.is_multiple_of(EVERY);
            if passed {
                self.pass();
            }
            self.ms += TICK;
            if passed {
                return;
            }
        }
    }

    fn run(&mut self, seconds: u64, answers: &dyn Fn(&Ask) -> Option<u64>) {
        (0..seconds).for_each(|_| self.step(answers));
    }

    fn tiers(&self) -> Vec<VideoTier> {
        let ids = self.drones.iter().map(|d| d.id.as_str());
        ids.map(|id| self.control.unfocused_tier(id).unwrap())
            .collect()
    }
}

/// The tier of every drone that has one, in order.
fn tiers(control: &FleetControl) -> impl Iterator<Item = (String, VideoTier)> + '_ {
    (0..).map_while(|n| {
        let id = format!("drone-{n:04}");
        let tier = control.unfocused_tier(&id)?;
        Some((id, tier))
    })
}

fn quick(_: &Ask) -> Option<u64> {
    Some(20)
}

#[test]
fn a_bad_access_point_of_the_router_lowers_its_drones_and_moves_none() {
    let mut bench = Bench::new([None, Some(0), Some(0)]);
    let slow = |_: &Ask| Some(400);
    bench.run(8, &slow);
    assert_eq!(bench.tiers(), [Grid, Low, Low]);
    assert_eq!(bench.router.aps[0].down, 1);
    // Bad for as long as it likes, with nothing left to lower.
    bench.run(60, &slow);
    assert_eq!(bench.tiers(), [Grid, Thumb, Thumb]);
    assert_eq!(bench.router.aps[0].down, 2);
    assert_eq!(bench.order, None);
}

#[test]
fn a_spent_hotspot_hands_over_its_own_drone_and_not_a_weaker_one_on_the_router() {
    let mut bench = Bench::new([None, Some(0), Some(0)]);
    bench.busy_pct = 95.0;
    let order = (0..60).find_map(|_| {
        bench.step(&quick);
        bench.order.take()
    });
    let want = Order::ToRadio {
        device_id: "drone-0000".into(),
        ap: "a".into(),
    };
    assert_eq!(order, Some(want));
    assert_eq!(bench.tiers()[1..], [Grid; 2]);
}

/// Polls that were on their way at the moment of a step fail after it. They are of
/// the same cause.
#[test]
fn a_channel_that_clears_after_a_step_costs_exactly_one() {
    for clears_after in (50..=3000).step_by(50) {
        let mut bench = Bench::new([Some(0); 12]);
        bench.run(10, &quick);
        let mut waited = 0;
        while bench.tiers() == [Grid; 12] {
            bench.step(&|_| None);
            waited += 1;
            assert!(waited < 15, "the first step");
        }
        // The pass was one tick ago.
        let clear = bench.ms - TICK + clears_after;
        for _ in 0..25 {
            bench.step(&|ask| (ask.at >= clear).then_some(20));
            assert_eq!(bench.tiers(), [Low; 12], "clears after {clears_after} ms");
        }
        bench.run(20, &quick);
        assert_eq!(bench.tiers(), [Grid; 12], "clears after {clears_after} ms");
    }
}

/// Twelve drones at `grid` are too much for the first access point, and at `low`
/// they are not. The second one has room. Later the first one has it too.
#[test]
fn twenty_four_drones_on_two_access_points_settle() {
    let mut bench = Bench::new((0..24).map(|n| Some(n % 2)));
    bench.run(10, &quick);
    let crowded = |ask: &Ask| (ask.ap == 1 || ask.load < 90.0).then_some(20);
    let (mut before, mut ups) = (bench.tiers(), Vec::new());
    for second in 0..3600u64 {
        bench.step(&crowded);
        let tiers = bench.tiers();
        let of = |ap: usize| tiers.iter().skip(ap).step_by(2);
        assert!(of(1).all(|t| *t == Grid), "at {second} s: {tiers:?}");
        assert!(of(0).all(|t| *t >= Low), "at {second} s: {tiers:?}");
        if tiers.iter().zip(&before).any(|(now, before)| now > before) {
            ups.push(second);
        }
        before = tiers;
    }
    // It tries for more ever more rarely.
    assert!((4..=9).contains(&ups.len()), "{ups:?}");
    let last = ups.windows(2).last().unwrap();
    assert!(last[1] - last[0] >= 600, "{ups:?}");
    // The next try after the channel clears lasts.
    bench.run(700, &quick);
    for _ in 0..600 {
        bench.step(&quick);
        assert_eq!(bench.tiers(), [Grid; 24]);
    }
}

#[test]
fn a_drone_whose_every_answer_comes_too_late_is_lowered_alone() {
    let mut bench = Bench::new([Some(0); 6]);
    bench.run(10, &quick);
    let late = |ask: &Ask| Some(if ask.drone == 0 { 2600 } else { 20 });
    bench.run(12, &late);
    assert_eq!(bench.tiers(), [Low, Grid, Grid, Grid, Grid, Grid]);
    bench.run(12, &late);
    assert_eq!(bench.tiers(), [Thumb, Grid, Grid, Grid, Grid, Grid]);
    // It is not raised for being gone.
    bench.run(120, &late);
    assert_eq!(bench.tiers()[0], Thumb);
}

#[test]
fn silent_drones_count_for_a_while_and_never_come_back_at_full_size() {
    let mut bench = Bench::new([Some(0); 6]);
    bench.run(10, &quick);
    let two_silent = |ask: &Ask| (ask.drone > 1).then_some(20);
    bench.run(12, &two_silent);
    assert_eq!(bench.tiers(), [Low; 6], "two of six are bad");
    bench.run(12, &two_silent);
    assert_eq!(bench.tiers(), [Thumb; 6]);
    for _ in 0..10 {
        bench.step(&two_silent);
        assert_eq!(bench.tiers(), [Thumb; 6], "gone, and still lowered");
    }
    for _ in 0..5 {
        bench.step(&quick);
        assert!(bench.tiers().iter().all(|t| *t < Grid), "back");
    }
    // Gone for good, they hold nobody down.
    bench.run(200, &two_silent);
    assert_eq!(bench.tiers()[2..], [Grid; 4]);
}
