use super::*;
use ados_link_model::config::{AdapterEntry, AdapterMatch, RadioGroup};
use AdapterRole::{Rx, Rxtx};

fn adapter(usb: &str) -> DetectedAdapter {
    DetectedAdapter {
        ifname: format!("wlx{}", usb.replace(['-', '.'], "")),
        mac: None,
        usb_path: Some(usb.into()),
        driver: "rtl88x2eu".into(),
        chipset: "RTL8812EU".into(),
        verified: true,
        usb_speed_mbps: Some(480),
        usb_degraded: false,
    }
}

/// `n` adapters on each named hub.
fn on_hubs(hubs: &[(&str, usize)]) -> Vec<DetectedAdapter> {
    hubs.iter()
        .flat_map(|(hub, n)| (1..=*n).map(move |port| adapter(&format!("{hub}.{port}"))))
        .collect()
}

fn auto(planner: &mut GroupPlanner, adapters: &[DetectedAdapter]) -> Vec<GroupAdapters> {
    planner.plan(
        adapters,
        &RadioAdaptersConfig::default(),
        149,
        &BTreeSet::new(),
    )
}

fn paths(g: &GroupAdapters) -> Vec<&str> {
    g.adapters.iter().map(|a| adapter_key(&a.adapter)).collect()
}

fn roles(g: &GroupAdapters) -> Vec<AdapterRole> {
    g.adapters.iter().map(|a| a.role).collect()
}

fn group<'a>(plan: &'a [GroupAdapters], id: &str) -> &'a GroupAdapters {
    plan.iter().find(|g| g.id == id).unwrap()
}

#[test]
fn the_adapters_decide_how_many_groups_run() {
    for (adapters, groups) in [
        (1, 1),
        (2, 1),
        (3, 1),
        (4, 2),
        (5, 2),
        (6, 3),
        (8, 4),
        (10, 4),
    ] {
        let plan = auto(&mut GroupPlanner::default(), &on_hubs(&[("1-1", adapters)]));
        assert_eq!(plan.len(), groups, "{adapters} adapters");
        let on: usize = plan.iter().map(|g| g.adapters.len()).sum();
        assert_eq!(on, adapters, "every adapter is used");
    }
}

#[test]
fn one_group_is_every_adapter_with_the_roles_it_had_without_groups() {
    let three = on_hubs(&[("1-1", 2), ("1-2", 1)]);
    let plan = auto(&mut GroupPlanner::default(), &three);
    assert_eq!(plan.len(), 1);
    assert_eq!(
        plan[0].adapters,
        resolve_roles(&three, &RadioAdaptersConfig::default(), false)
    );
}

#[test]
fn a_dead_hub_takes_at_most_one_adapter_from_a_group() {
    let plan = auto(
        &mut GroupPlanner::default(),
        &on_hubs(&[("1-1", 4), ("2-1", 4)]),
    );
    assert_eq!(plan.len(), 4);
    let mut transmit_on = BTreeMap::new();
    for g in &plan {
        let hubs: BTreeSet<_> = g.adapters.iter().map(|a| hub(&a.adapter)).collect();
        assert_eq!(hubs.len(), 2, "{} is on one hub", g.id);
        let tx: Vec<_> = g.adapters.iter().filter(|a| a.role == Rxtx).collect();
        assert_eq!(tx.len(), 1);
        *transmit_on.entry(hub(&tx[0].adapter)).or_insert(0) += 1;
    }
    assert!(
        transmit_on.values().all(|n| *n == 2),
        "the transmitters are spread over the hubs: {transmit_on:?}"
    );
}

/// Whatever the hubs, no more groups share one than have to: of `2n` adapters
/// in pairs, a hub with more than `n` must pair some of its own.
#[test]
fn no_pair_shares_a_hub_unless_the_hubs_force_it() {
    for a in 0..=8usize {
        for b in 0..=(8 - a) {
            let c = 8 - a - b;
            let plan = auto(
                &mut GroupPlanner::default(),
                &on_hubs(&[("1-1", a), ("1-2", b), ("3-4", c)]),
            );
            let shared = plan
                .iter()
                .filter(|g| hub(&g.adapters[0].adapter) == hub(&g.adapters[1].adapter))
                .count();
            let forced = a.max(b).max(c).saturating_sub(4);
            assert_eq!(shared, forced, "hubs of {a}, {b} and {c}");
        }
    }
}

#[test]
fn a_lost_transmitter_is_replaced_in_its_group_and_no_other_group_changes() {
    let mut planner = GroupPlanner::default();
    let all = on_hubs(&[("1-1", 4), ("2-1", 4)]);
    let before = auto(&mut planner, &all);
    let lost = group(&before, "g2")
        .adapters
        .iter()
        .find(|a| a.role == Rxtx)
        .map(|a| adapter_key(&a.adapter).to_owned())
        .unwrap();
    let left: Vec<_> = all
        .iter()
        .filter(|a| adapter_key(a) != lost)
        .cloned()
        .collect();
    let after = auto(&mut planner, &left);
    assert_eq!(after.len(), 4, "seven adapters keep the four groups");
    assert_eq!(roles(group(&after, "g2")), [Rxtx]);
    for id in ["g1", "g3", "g4"] {
        assert_eq!(paths(group(&after, id)), paths(group(&before, id)), "{id}");
    }

    // Both gone: the group waits for them, and still nobody else moves.
    let left: Vec<_> = left
        .into_iter()
        .filter(|a| !paths(group(&after, "g2")).contains(&adapter_key(a)))
        .collect();
    let without = auto(&mut planner, &left);
    assert!(group(&without, "g2").adapters.is_empty());
    assert_eq!(paths(group(&without, "g1")), paths(group(&before, "g1")));
    // And they come back to it.
    assert_eq!(auto(&mut planner, &all), before);
}

#[test]
fn adapters_that_appear_one_by_one_end_up_two_to_a_group() {
    let mut planner = GroupPlanner::default();
    let all = on_hubs(&[("1-1", 4), ("2-1", 4)]);
    for n in 1..=8 {
        auto(&mut planner, &all[..n]);
    }
    let sizes: Vec<usize> = auto(&mut planner, &all)
        .iter()
        .map(|g| g.adapters.len())
        .collect();
    assert_eq!(sizes, [2, 2, 2, 2]);
}

#[test]
fn a_group_that_holds_drones_runs_while_there_is_an_adapter_for_it() {
    let held: BTreeSet<String> = ["g1".to_owned(), "g4".to_owned()].into();
    let cfg = RadioAdaptersConfig::default();
    let ids = |adapters: usize| -> Vec<String> {
        GroupPlanner::default()
            .plan(&on_hubs(&[("1-1", adapters)]), &cfg, 149, &held)
            .into_iter()
            .map(|g| g.id)
            .collect()
    };
    assert_eq!(ids(1), ["g1"]);
    assert_eq!(ids(2), ["g1", "g4"]);
    assert_eq!(ids(4), ["g1", "g4"]);
    assert_eq!(ids(6), ["g1", "g2", "g4"]);
}

#[test]
fn an_operator_s_choice_of_group_and_role_wins() {
    let entry = |usb: &str, role, group: Option<&str>| AdapterEntry {
        matcher: AdapterMatch {
            mac: None,
            usb_path: Some(usb.into()),
        },
        role,
        antenna: None,
        group: group.map(str::to_owned),
    };
    let cfg = RadioAdaptersConfig {
        adapters: vec![
            entry("1-1.1", Rxtx, Some("g3")),
            entry("1-1.2", Rx, Some("g9")),
            entry("1-1.3", AdapterRole::Survey, None),
        ],
        groups: vec![
            RadioGroup {
                id: "g1".into(),
                channel: Some(157),
            },
            RadioGroup {
                id: "g3".into(),
                channel: Some(161),
            },
        ],
    };
    // Two link adapters would be one group; the choice makes it two.
    let plan = GroupPlanner::default().plan(&on_hubs(&[("1-1", 3)]), &cfg, 149, &BTreeSet::new());
    assert_eq!(plan.len(), 2);
    assert_eq!(paths(group(&plan, "g3")), ["1-1.1"]);
    assert_eq!(group(&plan, "g3").channel, 161);
    let first = group(&plan, "g1");
    assert_eq!(
        paths(first),
        ["1-1.2", "1-1.3"],
        "the survey adapter is listed"
    );
    assert_eq!(first.adapters[1].role, AdapterRole::Survey);
}

#[test]
fn a_station_that_gets_a_second_group_stays_on_its_own_channel() {
    let cfg = RadioAdaptersConfig::default();
    let four = on_hubs(&[("1-1", 4)]);
    let channels = |home| -> Vec<(String, u8)> {
        let plan = GroupPlanner::default().plan(&four, &cfg, home, &BTreeSet::new());
        plan.into_iter().map(|g| (g.id, g.channel)).collect()
    };
    assert_eq!(channels(157), [("g1".into(), 157), ("g2".into(), 153)]);
    assert_eq!(channels(153), [("g1".into(), 153), ("g3".into(), 161)]);
}
