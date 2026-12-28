use super::*;

/// A one-hotspot, two-drone station whose clock the test moves.
struct Bench {
    controller: Controller,
    policy: FleetPolicy,
    start: Instant,
    second: u64,
    held: BTreeSet<String>,
    retry_d2: Option<f64>,
}

impl Bench {
    fn new() -> Self {
        Self {
            controller: Controller::default(),
            policy: FleetPolicy::default(),
            start: Instant::now(),
            second: 0,
            held: BTreeSet::new(),
            retry_d2: Some(1.0),
        }
    }

    /// `seconds` passes at this airtime; the tiers of d1 and d2 after them.
    fn run(&mut self, seconds: u64, busy: Option<f64>) -> (VideoTier, VideoTier) {
        let drone = |id: &str, retry_pct| DroneLink {
            device_id: id.into(),
            ap_id: Some("a".into()),
            verdict: verdict::on_hotspot(retry_pct),
            ..Default::default()
        };
        let drones = [drone("d1", Some(1.0)), drone("d2", self.retry_d2)];
        let airtime = verdict::hotspot(busy, &self.policy);
        let hotspots = BTreeMap::from([("a".to_string(), airtime)]);
        let mut last = (VideoTier::Main, VideoTier::Main);
        for _ in 0..seconds {
            let now = self.start + Duration::from_secs(self.second);
            let tiers = self
                .controller
                .tick(now, &self.policy, &hotspots, &drones, &self.held);
            last = (tiers["d1"], tiers["d2"]);
            self.second += 1;
        }
        last
    }
}

use VideoTier::{Grid, Low, Thumb};

#[test]
fn a_busy_hotspot_steps_down_after_five_seconds_and_again_after_five_more() {
    let mut b = Bench::new();
    // Five seconds need six readings: the first starts the clock.
    assert_eq!(b.run(5, Some(71.0)), (Grid, Grid));
    assert_eq!(b.run(1, Some(71.0)), (Low, Low));
    assert_eq!(b.run(4, Some(71.0)), (Low, Low));
    assert_eq!(b.run(1, Some(71.0)), (Thumb, Thumb));
    // There is nothing below, and nothing to pay back later.
    assert!(!b.controller.is_spent("a"), "the last step may still help");
    assert_eq!(b.run(4, Some(99.0)), (Thumb, Thumb));
    assert!(!b.controller.is_spent("a"));
    assert_eq!(b.run(60, Some(99.0)), (Thumb, Thumb));
    assert!(b.controller.is_spent("a"));
    b.run(1, Some(60.0));
    assert!(!b.controller.is_spent("a"));
    assert_eq!(b.run(31, Some(10.0)), (Low, Low));
}

#[test]
fn a_quiet_hotspot_steps_up_one_tier_every_thirty_seconds() {
    let mut b = Bench::new();
    b.run(11, Some(90.0));
    assert_eq!(b.run(30, Some(49.0)), (Thumb, Thumb));
    assert_eq!(b.run(1, Some(49.0)), (Low, Low));
    assert_eq!(b.run(29, Some(49.0)), (Low, Low));
    assert_eq!(b.run(1, Some(49.0)), (Grid, Grid));
    // Never above what the operator chose.
    assert_eq!(b.run(120, Some(0.0)), (Grid, Grid));
}

#[test]
fn airtime_between_or_on_the_limits_holds_and_restarts_the_wait() {
    let mut b = Bench::new();
    assert_eq!(
        b.run(60, Some(70.0)),
        (Grid, Grid),
        "the limit is not over it"
    );
    b.run(4, Some(80.0));
    b.run(1, Some(60.0));
    assert_eq!(b.run(5, Some(80.0)), (Grid, Grid));
    assert_eq!(b.run(1, Some(80.0)), (Low, Low));
    assert_eq!(b.run(90, Some(50.0)), (Low, Low));
}

#[test]
fn unknown_airtime_never_moves_anything() {
    let mut b = Bench::new();
    assert_eq!(b.run(120, None), (Grid, Grid));
    b.run(6, Some(90.0));
    assert_eq!(b.run(120, None), (Low, Low));
    // Nor does it let two short bad spells add up.
    b.run(4, Some(90.0));
    b.run(1, None);
    assert_eq!(b.run(4, Some(90.0)), (Low, Low));
}

#[test]
fn a_drone_with_a_bad_link_steps_down_alone_and_recovers() {
    let mut b = Bench::new();
    b.retry_d2 = Some(30.0);
    assert_eq!(
        b.run(60, Some(60.0)),
        (Grid, Grid),
        "the limit is not over it"
    );
    b.retry_d2 = Some(31.0);
    assert_eq!(b.run(5, Some(60.0)), (Grid, Grid));
    assert_eq!(b.run(1, Some(60.0)), (Grid, Low));
    b.retry_d2 = None;
    assert_eq!(b.run(60, Some(60.0)), (Grid, Low));
    b.retry_d2 = Some(2.0);
    assert_eq!(b.run(30, Some(60.0)), (Grid, Low));
    assert_eq!(b.run(1, Some(60.0)), (Grid, Grid));
}

#[test]
fn a_held_drone_is_left_as_it_is_and_catches_up_when_handed_back() {
    let mut b = Bench::new();
    b.held.insert("d1".into());
    b.retry_d2 = Some(1.0);
    assert_eq!(b.run(6, Some(90.0)), (Grid, Low));
    // A bad link of its own does not lower it either.
    b.held = ["d2".to_string()].into();
    b.retry_d2 = Some(90.0);
    assert_eq!(b.run(4, Some(60.0)), (Low, Low));
    b.run(30, Some(60.0));
    b.held.clear();
    assert_eq!(b.run(5, Some(60.0)), (Low, Low));
    assert_eq!(b.run(1, Some(60.0)), (Low, Thumb));
}

#[test]
fn the_policys_tier_is_the_ceiling() {
    let mut b = Bench::new();
    b.policy.grid_tier = GridTier::Low;
    assert_eq!(b.run(1, Some(10.0)), (Low, Low));
    assert_eq!(b.run(6, Some(90.0)), (Thumb, Thumb));
    b.policy.grid_tier = GridTier::Thumb;
    assert_eq!(b.run(60, Some(90.0)), (Thumb, Thumb));
}

#[test]
fn a_drone_is_told_on_a_change_and_to_keep_its_lease() {
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let mut lease = TierLease::default();
    assert_eq!(lease.due(Grid, false, at(0)), Some(Grid));
    lease.taken(Grid, Some(true), at(0));
    assert_eq!(lease.due(Grid, false, at(9)), None);
    assert_eq!(lease.due(Low, false, at(9)), Some(Low));
    assert_eq!(lease.due(Grid, false, at(10)), Some(Grid));
    lease.failed(at(10));
    assert_eq!(lease.due(Low, false, at(12)), None);
    assert_eq!(lease.due(Low, false, at(13)), Some(Low));
}

#[test]
fn focus_raises_only_a_drone_with_one_encoder() {
    let t0 = Instant::now();
    let mut lease = TierLease::default();
    assert_eq!(lease.due(Grid, true, t0), Some(Grid), "not known yet");
    lease.taken(Grid, Some(true), t0);
    assert_eq!(lease.due(Grid, true, t0), None);
    lease.taken(Grid, Some(false), t0);
    assert_eq!(lease.due(Grid, true, t0), Some(VideoTier::Main));
}
