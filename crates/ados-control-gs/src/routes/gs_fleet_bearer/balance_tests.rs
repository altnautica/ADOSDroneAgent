use super::*;

/// Four drones on hotspot `a`, all heard on the radio and in steady flight, the
/// second the weakest, with a clock the test moves.
struct Bench {
    balancer: Balancer,
    hotspot: Hotspot,
    groups: Vec<Group>,
    drones: Vec<Drone>,
    start: Instant,
    second: u64,
}

fn group(id: &str, load: f64) -> Group {
    Group {
        id: id.into(),
        load,
        without_wifi: 0.0,
    }
}

impl Bench {
    fn new() -> Self {
        let signals = [-60, -80, -70, -50];
        let drones = (1u8..)
            .zip(signals)
            .map(|(slot, signal)| Drone {
                device_id: format!("d{slot}"),
                slot,
                bearer: Bearer::Wifi,
                ap: Some("a".into()),
                signal_dbm: Some(signal),
                group: "g1".into(),
                phase: Some(Phase::Steady),
                on_radio: true,
                rested: true,
                thumb_pct: 3.0,
                low_pct: 9.6,
                ..Default::default()
            })
            .collect();
        Self {
            balancer: Balancer::default(),
            hotspot: Hotspot {
                id: "a".into(),
                busy_pct: Some(80.0),
                spent: true,
                quiet: false,
            },
            groups: vec![group("g1", 12.0)],
            drones,
            start: Instant::now(),
            second: 0,
        }
    }

    fn step(&mut self) -> Option<Order> {
        let now = self.start + Duration::from_secs(self.second);
        self.second += 1;
        let hotspots = std::slice::from_ref(&self.hotspot);
        self.balancer
            .next(now, hotspots, &self.groups, &self.drones)
    }

    /// A change of group is over.
    fn over(&mut self, id: &str, moved: bool) {
        let now = self.start + Duration::from_secs(self.second);
        self.balancer.regrouped(id, moved, now);
    }

    /// The first order within `seconds`, and how long it took.
    fn run(&mut self, seconds: u64) -> Option<(u64, Order)> {
        let from = self.second;
        (0..seconds).find_map(|_| Some((self.second - from, self.step()?)))
    }
}

fn to_radio(id: &str) -> Order {
    Order::ToRadio {
        device_id: id.into(),
        ap: "a".into(),
    }
}

fn regroup(id: &str, group: &str) -> Order {
    Order::Regroup {
        device_id: id.into(),
        group: group.into(),
    }
}

#[test]
fn the_weakest_drone_goes_first_and_the_next_twenty_seconds_later() {
    let mut b = Bench::new();
    assert_eq!(b.run(1), Some((0, to_radio("d2"))));
    b.drones[1].bearer = Bearer::Rtl;
    assert_eq!(b.run(60), Some((19, to_radio("d3"))));
}

#[test]
fn nothing_moves_while_video_can_still_be_lowered_or_airtime_is_unknown() {
    let mut b = Bench::new();
    b.hotspot.spent = false;
    assert_eq!(b.run(60), None);
    b.hotspot.spent = true;
    b.hotspot.busy_pct = None;
    assert_eq!(b.run(60), None);
}

#[test]
fn a_move_has_to_gain_more_than_ten_percent() {
    let mut b = Bench::new();
    // With d2 at low the group is at 59.4 + 9.6 - 3 = 66 %.
    b.groups = vec![group("g1", 59.4)];
    b.hotspot.busy_pct = Some(76.0);
    assert_eq!(b.run(60), None);
    b.hotspot.busy_pct = Some(76.1);
    assert_eq!(b.run(1), Some((0, to_radio("d2"))));
    // However busy the hotspot is, a group is never filled past its budget.
    let mut b = Bench::new();
    b.groups = vec![group("g1", 64.0)];
    b.hotspot.busy_pct = Some(100.0);
    assert_eq!(b.run(60), None);
}

#[test]
fn the_group_with_the_most_free_airtime_takes_the_drone() {
    let mut b = Bench::new();
    b.groups = vec![group("g1", 30.0), group("g2", 20.0), group("g3", 28.0)];
    // It changes channel while Wi-Fi still carries it. Nothing else moves until
    // it is there, and it is asked for again before it leaves Wi-Fi.
    assert_eq!(b.run(1), Some((0, regroup("d2", "g2"))));
    assert_eq!(b.run(60), None);
    b.over("d2", true);
    b.drones[1].group = "g2".into();
    assert_eq!(b.run(60), Some((20, to_radio("d2"))));

    // One that will not change group is carried by its own.
    let mut b = Bench::new();
    b.groups = vec![group("g1", 30.0), group("g2", 20.0)];
    assert_eq!(b.run(1), Some((0, regroup("d2", "g2"))));
    b.over("d2", false);
    assert_eq!(b.run(60), Some((20, to_radio("d2"))));
}

#[test]
fn a_drone_in_focus_or_in_a_phase_that_forbids_it_never_moves() {
    for phase in [
        Some(Phase::Takeoff),
        Some(Phase::Landing),
        Some(Phase::Returning),
        None,
    ] {
        let mut b = Bench::new();
        b.drones[1].phase = phase;
        assert_eq!(b.run(1), Some((0, to_radio("d3"))), "{phase:?}");
        for d in &mut b.drones {
            d.phase = phase;
        }
        assert_eq!(b.run(60), None, "{phase:?}");
    }
    let mut b = Bench::new();
    b.drones[1].focus = true;
    b.drones[2].on_radio = false;
    b.drones[0].rested = false;
    assert_eq!(b.run(1), Some((0, to_radio("d4"))));
}

#[test]
fn a_moved_drone_comes_back_once_the_hotspot_has_been_quiet_for_long_enough() {
    let mut b = Bench::new();
    b.hotspot = Hotspot {
        id: "a".into(),
        busy_pct: Some(40.0),
        spent: false,
        quiet: true,
    };
    for d in &mut b.drones[1..3] {
        d.bearer = Bearer::Rtl;
        d.parked = true;
    }
    let back = |id: &str| Order::ToWifi {
        device_id: id.into(),
    };
    // Not while it lands, and not before the thirty seconds.
    b.drones[2].phase = Some(Phase::Landing);
    assert_eq!(b.run(60), Some((30, back("d2"))));
    b.drones[1].parked = false;
    b.drones[2].phase = Some(Phase::Steady);
    assert_eq!(b.run(60), Some((19, back("d3"))));
    // A busy second starts the wait again.
    b.hotspot.quiet = false;
    b.step();
    b.hotspot.quiet = true;
    assert_eq!(b.run(60), Some((30, back("d3"))));
}

#[test]
fn drones_on_the_ground_are_spread_over_the_groups_ahead_of_need() {
    let mut b = Bench::new();
    b.hotspot.spent = false;
    let spread = |b: &mut Bench| {
        for id in ["g1", "g2", "g3"] {
            let load = b.drones.iter().filter(|d| d.group == id).count() as f64 * 9.6;
            let at = b.groups.iter().position(|g| g.id == id);
            let g = Group {
                without_wifi: load,
                ..group(id, 0.0)
            };
            match at {
                Some(at) => b.groups[at] = g,
                None => b.groups.push(g),
            }
        }
    };
    spread(&mut b);
    assert_eq!(b.run(60), None, "not in flight");
    for d in &mut b.drones {
        d.phase = Some(Phase::Ground);
    }
    let mut moves = Vec::new();
    while let Some((_, Order::Regroup { device_id, group })) = b.run(60) {
        b.over(&device_id, true);
        let d = b.drones.iter_mut().find(|d| d.device_id == device_id);
        d.unwrap().group = group;
        moves.push(device_id);
        spread(&mut b);
    }
    // 2, 1, 1: another move would gain nothing.
    assert_eq!(moves, ["d1", "d2"]);
}

#[test]
fn a_channel_over_its_budget_is_relieved_in_flight() {
    let mut b = Bench::new();
    b.hotspot.spent = false;
    b.groups = vec![group("g1", 72.0), group("g2", 30.0)];
    assert_eq!(b.run(60), None, "the drones on Wi-Fi do not fill it");
    b.drones[3].bearer = Bearer::Rtl;
    assert_eq!(b.run(1), Some((0, regroup("d4", "g2"))));
    b.over("d4", false);
    assert_eq!(b.run(200), None, "it said no");
    b.groups[0].load = 70.0;
    assert_eq!(b.run(400), None, "within its budget");
}
