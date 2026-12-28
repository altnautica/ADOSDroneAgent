use super::VideoTier::{Low, Main, Thumb};
use super::*;

const COST: Cost = Cost {
    fec: (8, 12),
    mcs: 1,
};

/// `count` drones of group `g1`, all carried by the radio at `mcs`.
fn fleet(count: u8, mcs: u8) -> Vec<RadioDrone> {
    (1..=count)
        .map(|slot| RadioDrone {
            device_id: format!("d{slot}"),
            group: "g1".into(),
            mcs: Some(mcs),
            carried: true,
            ..Default::default()
        })
        .collect()
}

fn ids(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

/// The tiers in slot order, from a plan that follows none.
fn tiers(drones: &[RadioDrone], focused: &[&str]) -> Vec<VideoTier> {
    let plan = plan(drones, &ids(focused), &BTreeMap::new(), &COST);
    drones.iter().map(|d| plan[&d.device_id]).collect()
}

#[test]
fn a_drone_on_wifi_keeps_the_lane_warm_and_one_on_the_radio_sends_low() {
    let mut drones = fleet(3, 1);
    drones[1].carried = false;
    assert_eq!(tiers(&drones, &[]), [Low, Thumb, Low]);
    // In focus on Wi-Fi: that is where its full quality goes.
    assert_eq!(tiers(&drones, &["d2"]), [Low, Thumb, Low]);
    drones[0].fixed = Some(Thumb);
    drones[2].fixed = Some(VideoTier::Grid);
    assert_eq!(tiers(&drones, &[]), [Thumb, Thumb, Low]);
}

#[test]
fn low_goes_to_as_many_as_the_budget_takes() {
    // 9.6 % each at low, 3 % at thumb: six at low and four at thumb are 69.7 %,
    // a seventh at low would be over.
    let got = tiers(&fleet(10, 1), &[]);
    assert_eq!(got.iter().filter(|t| **t == Low).count(), 6, "{got:?}");
    assert_eq!(got[..6], [Low; 6]);
    let drones = fleet(10, 1);
    let plan = plan(&drones, &ids(&[]), &BTreeMap::new(), &COST);
    let load = load("g1", &drones, &plan, &COST);
    assert!((69.0..=GROUP_BUDGET_PCT).contains(&load), "{load}");
}

#[test]
fn full_quality_takes_only_the_room_that_is_left() {
    // Six at low leave no room for 48 % more at the lowest rate.
    assert_eq!(tiers(&fleet(6, 1), &["d3"]), [Low; 6]);
    // Two do.
    assert_eq!(tiers(&fleet(2, 1), &["d2"]), [Low, Main]);
    // At twice the rate six leave room for two.
    let got = tiers(&fleet(6, 3), &["d1", "d2", "d3"]);
    assert_eq!(got, [Main, Main, Low, Low, Low, Low]);
}

#[test]
fn a_drone_that_sends_full_quality_keeps_it_while_it_is_watched() {
    let mut drones = fleet(2, 1);
    let before = plan(&drones, &ids(&["d1"]), &BTreeMap::new(), &COST);
    assert_eq!(before["d1"], Main);
    // Four more drones lose Wi-Fi.
    drones = fleet(6, 1);
    let after = plan(&drones, &ids(&["d1"]), &before, &COST);
    assert_eq!(after["d1"], Main);
    assert_eq!(after.values().filter(|t| **t == Low).count(), 0);
    let let_go = plan(&drones, &ids(&[]), &after, &COST);
    assert!(let_go.values().all(|t| *t == Low));
}

#[test]
fn the_only_drone_sends_full_quality() {
    assert_eq!(tiers(&fleet(1, 1), &[]), [Main]);
    let mut on_wifi = fleet(1, 1);
    on_wifi[0].carried = false;
    assert_eq!(tiers(&on_wifi, &[]), [Thumb]);
}

#[test]
fn a_single_encoder_on_wifi_costs_what_it_sends() {
    let mut drones = fleet(4, 1);
    drones[3].carried = false;
    drones[3].says = Some(Main);
    // It takes 50 % and the three others 9 % at thumb: one of them fits at low.
    assert_eq!(tiers(&drones, &[]), [Low, Thumb, Thumb, Thumb]);
}

#[test]
fn groups_do_not_share_a_budget() {
    let mut drones = fleet(8, 1);
    for d in &mut drones[4..] {
        d.group = "g2".into();
    }
    assert_eq!(tiers(&drones, &[]), [Low; 8]);
    let all = load_without_wifi("g2", &drones, &COST);
    assert!((all - 4.0 * COST.share(Low, Some(1))).abs() < 1e-9);
}
