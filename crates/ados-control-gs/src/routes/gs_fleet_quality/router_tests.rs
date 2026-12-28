//! Drones on the operator's router, judged by their answers and their picture.

use super::VideoTier::{Grid, Low, Thumb};
use super::*;

const AP: &str = "router-020000000101";

/// Drones `d1` onwards on one access point, polled once a second.
struct Field {
    controller: Controller,
    start: Instant,
    second: u64,
    polls: Vec<Polls>,
    /// How long each drone takes to answer; `None` for no answer in time.
    answers: Vec<Option<u64>>,
    ages: Vec<Option<u64>>,
    tiers: Vec<VideoTier>,
}

impl Field {
    fn new(drones: usize) -> Self {
        Self {
            controller: Controller::default(),
            start: Instant::now(),
            second: 0,
            polls: vec![Polls::default(); drones],
            answers: vec![Some(20); drones],
            ages: vec![Some(0); drones],
            tiers: vec![Grid; drones],
        }
    }

    fn pass(&mut self, listening: bool) {
        let now = self.start + Duration::from_secs(self.second);
        for (polls, answer) in self.polls.iter_mut().zip(&self.answers) {
            match answer {
                Some(ms) => polls.answered(now, Duration::from_millis(*ms)),
                None => polls.lost(now),
            }
        }
        let mut drones: Vec<DroneLink> = (0..self.polls.len())
            .map(|i| {
                let device_id = format!("d{}", i + 1);
                let from = self.controller.counts_from(&device_id, Some(AP));
                let (sends, age) = (Some(self.tiers[i]), self.ages[i]);
                DroneLink {
                    device_id,
                    ap_id: Some(AP.into()),
                    verdict: match listening {
                        true => verdict::on_router(&self.polls[i], from, now, sends, age),
                        false => Verdict::Neither,
                    },
                    silent: !listening,
                }
            })
            .collect();
        let aps = verdict::access_points(&mut drones);
        let policy = FleetPolicy::default();
        let tiers = self
            .controller
            .tick(now, &policy, &aps, &drones, &BTreeSet::new());
        self.tiers = drones.iter().map(|d| tiers[&d.device_id]).collect();
        self.second += 1;
    }

    fn run(&mut self, seconds: u64) -> &[VideoTier] {
        (0..seconds).for_each(|_| self.pass(true));
        &self.tiers
    }

    /// Run until a drone changes tier, which has to happen after `seconds` passes.
    fn until_change(&mut self, seconds: u64) -> &[VideoTier] {
        let before = self.tiers.clone();
        self.run(seconds - 1);
        assert_eq!(self.tiers, before, "too early");
        self.run(1);
        assert_ne!(self.tiers, before, "too late");
        &self.tiers
    }
}

/// Six drones, the first two with slow answers until their median shows it.
fn two_of_six_slow() -> Field {
    let mut f = Field::new(6);
    f.run(10);
    f.answers[..2].fill(Some(400));
    // Two slow answers in five do not move the median.
    f.run(2);
    f
}

#[test]
fn two_bad_drones_of_six_lower_all_six_one_tier_at_a_time() {
    let mut f = two_of_six_slow();
    assert_eq!(f.until_change(6), [Low; 6]);
    // Three seconds for the lower tier to show, then the full wait again.
    assert_eq!(f.until_change(8), [Thumb; 6]);
    assert_eq!(f.controller.down(AP), 2);
}

#[test]
fn when_the_access_point_recovers_nobody_owes_a_step() {
    let mut f = two_of_six_slow();
    f.until_change(6);
    f.answers.fill(Some(20));
    assert_eq!(f.run(20), [Low; 6]);
    assert_eq!(f.run(20), [Grid; 6]);
}

#[test]
fn the_one_that_stays_bad_steps_down_on_its_own_and_not_at_once() {
    let mut f = two_of_six_slow();
    f.until_change(6);
    // The second one gets better: the first is not a third of six.
    f.polls[1] = Polls::default();
    f.answers[1] = Some(20);
    assert_eq!(f.until_change(8), [Thumb, Low, Low, Low, Low, Low]);
}

#[test]
fn a_bad_spell_counts_from_its_start_when_the_access_point_did_not_step() {
    let mut f = two_of_six_slow();
    f.run(3);
    f.polls[1] = Polls::default();
    f.answers[1] = Some(20);
    assert_eq!(f.until_change(3), [Low, Grid, Grid, Grid, Grid, Grid]);
}

#[test]
fn one_bad_drone_of_six_steps_down_alone() {
    let mut f = Field::new(6);
    f.run(10);
    f.answers[2] = None;
    assert_eq!(f.until_change(6), [Grid, Grid, Low, Grid, Grid, Grid]);
    assert_eq!(f.controller.down(AP), 0);
}

#[test]
fn a_single_lost_poll_lowers_nobody() {
    let mut f = Field::new(1);
    f.run(10);
    f.answers[0] = None;
    f.run(1);
    f.answers[0] = Some(20);
    assert_eq!(f.run(60), [Grid]);
}

#[test]
fn a_stalled_picture_lowers_its_drone_alone() {
    let mut f = Field::new(3);
    f.run(10);
    f.ages[1] = Some(4000);
    assert_eq!(f.until_change(6), [Grid, Low, Grid]);
    // It goes on standing still once the lower tier is in force.
    assert_eq!(f.until_change(10), [Grid, Thumb, Grid]);
}

#[test]
fn a_drone_at_thumb_comes_back_up_on_a_good_link() {
    let mut f = Field::new(1);
    f.answers[0] = Some(400);
    assert_eq!(f.run(14), [Thumb]);
    // One picture a second: its age says nothing.
    f.ages[0] = Some(1000);
    f.answers[0] = Some(20);
    // The answers count again three seconds after the step.
    assert_eq!(f.until_change(33), [Low]);
}

#[test]
fn an_access_point_whose_drones_all_went_silent_keeps_its_steps() {
    let mut f = two_of_six_slow();
    f.until_change(6);
    for _ in 0..60 {
        f.pass(false);
        assert_eq!(f.tiers, [Low; 6]);
    }
    f.answers.fill(Some(20));
    assert_eq!(f.run(1), [Low; 6]);
}

#[test]
fn a_router_drone_is_judged_on_the_limits() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let polls = |ms| {
        let mut polls = Polls::default();
        polls.answered(at(0), Duration::from_millis(ms));
        polls
    };
    let on = |ms, sends, age| verdict::on_router(&polls(ms), None, at(1000), sends, age);
    assert_eq!(on(300, None, None), Verdict::Neither);
    assert_eq!(on(301, None, None), Verdict::Bad);
    assert_eq!(on(100, None, None), Verdict::Neither);
    assert_eq!(on(99, None, None), Verdict::Good);
    assert_eq!(on(20, Some(Grid), Some(499)), Verdict::Good);
    assert_eq!(on(20, Some(Grid), Some(500)), Verdict::Neither);
    assert_eq!(on(20, Some(Grid), Some(1500)), Verdict::Neither);
    assert_eq!(on(20, Some(Low), Some(1501)), Verdict::Bad);
    // No camera, one picture a second, or carried by the radio.
    assert_eq!(on(20, Some(Grid), None), Verdict::Good);
    assert_eq!(on(20, Some(Thumb), Some(9000)), Verdict::Good);
    assert_eq!(on(20, None, Some(9000)), Verdict::Good);
    let unasked = verdict::on_router(&Polls::default(), None, t0, Some(Grid), Some(0));
    assert_eq!(unasked, Verdict::Neither);
    // What was sent before a step, or stood still then, and what is long ago.
    let since = |from, now, age| verdict::on_router(&polls(400), from, now, Some(Low), age);
    assert_eq!(since(Some(at(1)), at(1000), None), Verdict::Neither);
    assert_eq!(since(Some(at(1)), at(1501), Some(9000)), Verdict::Neither);
    assert_eq!(since(Some(at(1)), at(1502), Some(9000)), Verdict::Bad);
    assert_eq!(since(None, at(15_000), None), Verdict::Bad);
    assert_eq!(since(None, at(15_001), None), Verdict::Neither);
}
