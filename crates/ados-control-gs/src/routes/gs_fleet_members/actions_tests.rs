use super::*;
use crate::routes::gs_fleet_members::tests::member_on;
use parking_lot::Mutex;

fn hotspot(id: &str, up: bool) -> HotspotView {
    HotspotView {
        id: id.into(),
        bssid: Some(format!("bssid-{id}")),
        max_stations: 15,
        stations: Some(1),
        up,
        ..Default::default()
    }
}

/// `count` drones on hotspot `ap`, the slots starting at `first`.
fn on(ap: &str, first: u8, count: u8) -> Vec<FleetMember> {
    (first..first + count)
        .map(|slot| FleetMember {
            ap_id: Some(ap.into()),
            slot,
            ..member_on(&format!("drone-{slot:04}"), Bearer::Wifi)
        })
        .collect()
}

fn fleet(members: Vec<FleetMember>, hotspots: Vec<HotspotView>) -> FleetMembers {
    FleetMembers {
        members,
        hotspots,
        ..Default::default()
    }
}

/// Rebalance `doc` with drones that answer `reply`; who was asked to go where.
async fn run(
    doc: &FleetMembers,
    reply: impl Fn(&str) -> Asked,
) -> (RebalanceResult, Vec<(String, String)>) {
    let asked = Mutex::new(Vec::new());
    let result = rebalance(doc, |id, bssid| {
        let answer = reply(&id);
        asked.lock().push((id, bssid));
        async move { answer }
    })
    .await;
    (result, asked.into_inner())
}

#[tokio::test]
async fn uneven_hotspots_are_evened_with_the_fewest_moves() {
    let members = [on("a", 1, 5), on("b", 6, 2)].concat();
    let doc = fleet(members, vec![hotspot("a", true), hotspot("b", true)]);
    let (result, asked) = run(&doc, |_| Asked::Moving).await;
    // Seven drones: four stay on the fuller one, three on the other.
    assert_eq!(asked, [("drone-0005".into(), "bssid-b".into())]);
    assert_eq!(result.moved, ["drone-0005"]);

    let even = fleet(
        [on("a", 1, 4), on("b", 5, 3)].concat(),
        vec![hotspot("a", true), hotspot("b", true)],
    );
    assert_eq!(
        run(&even, |_| Asked::Moving).await.0,
        RebalanceResult::default()
    );
}

#[tokio::test]
async fn an_armed_drone_stays_and_is_reported_and_a_focused_one_goes_last() {
    let mut members = on("a", 1, 4);
    members[3].armed = Some(true);
    members[2].focus = true;
    let doc = fleet(members, vec![hotspot("a", true), hotspot("b", true)]);
    // The station does not know drone 2 is armed; the drone does.
    let (result, _) = run(&doc, |id| match id {
        "drone-0002" => Asked::Armed("armed".into()),
        _ => Asked::Moving,
    })
    .await;
    assert_eq!(result.skipped_armed, ["drone-0004", "drone-0002"]);
    assert_eq!(result.moved, ["drone-0001", "drone-0003"]);
}

#[tokio::test]
async fn nobody_is_sent_to_a_radio_that_is_down_or_full() {
    let members = on("a", 1, 6);
    let doc = fleet(
        members.clone(),
        vec![hotspot("a", true), hotspot("b", false)],
    );
    assert!(run(&doc, |_| Asked::Moving).await.1.is_empty());

    let mut small = hotspot("b", true);
    small.max_stations = 1;
    let doc = fleet(members, vec![hotspot("a", true), small]);
    assert_eq!(run(&doc, |_| Asked::Moving).await.0.moved.len(), 1);
}

#[test]
fn a_move_is_refused_with_the_reason() {
    let mut full = hotspot("c", true);
    full.stations = Some(15);
    let radios = [
        hotspot("a", true),
        hotspot("b", false),
        full,
        hotspot("d", true),
    ];
    let mut member = on("a", 1, 1).remove(0);
    let go = |m: &FleetMember, to: &str| destination(m, &radios, to);
    assert_eq!(go(&member, "d").as_deref(), Ok("bssid-d"));
    for to in ["a", "b", "c", "x"] {
        assert!(go(&member, to).is_err(), "{to}");
    }
    member.armed = Some(true);
    let armed = Stays::Because("The drone is armed. Disarm it to move it.".into());
    assert_eq!(go(&member, "d"), Err(armed));
    member.armed = None;
    member.bearer = Bearer::Rtl;
    assert!(go(&member, "d").is_err());
}

#[tokio::test]
async fn a_drone_on_the_router_goes_to_no_hotspot() {
    let radios = vec![hotspot("a", true), hotspot("b", true)];
    let via_router = |slot: u8| FleetMember {
        via_router: true,
        slot,
        ..member_on(&format!("drone-{slot:04}"), Bearer::Wifi)
    };
    // It is told so before anything that would change by waiting.
    let mut member = via_router(1);
    member.armed = Some(true);
    assert_eq!(destination(&member, &radios, "a"), Err(Stays::OnRouter));
    let refusal = on_router();
    assert_eq!(refusal.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(refusal.into_body(), 4096).await;
    let body: Value = serde_json::from_slice(&body.unwrap()).unwrap();
    assert_eq!(body["detail"]["error"]["code"], "E_ON_ROUTER");

    // Nor do they count when the hotspots are evened out.
    let members = [on("a", 1, 2), (3..9).map(via_router).collect()].concat();
    let (_, asked) = run(&fleet(members, radios), |_| Asked::Moving).await;
    assert_eq!(asked, [("drone-0002".into(), "bssid-b".into())]);
}
