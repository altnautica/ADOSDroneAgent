//! Removing a drone, against drones that answer over a real socket.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::routing::post;
use axum::Router;

use super::super::tests::{drone_at, member_on, signing_drone, slot};
use super::*;

const A: &str = "drone-0001";
const B: &str = "drone-0002";

#[test]
fn force_is_read_as_every_route_without_a_body_reads_it() {
    let force = |query: &str| {
        let uri = format!("/x{query}").parse().unwrap();
        Query::<RemoveQuery>::try_from_uri(&uri).unwrap().0.force
    };
    assert!(force("?force=1") && force("?force=true"));
    assert!(!force("") && !force("?force=0") && !force("?force=false"));
}

/// A drone's leave route, which refuses while `armed` and keeps what it was sent.
fn leaving(armed: Arc<AtomicBool>, sent: Arc<parking_lot::Mutex<Vec<Value>>>) -> Router {
    let answer = move |Json(body): Json<Value>| async move {
        sent.lock().push(body);
        if armed.load(Ordering::SeqCst) {
            let why = json!({"error": "E_ARMED", "detail": "The drone is armed."});
            return (StatusCode::CONFLICT, Json(why));
        }
        (StatusCode::OK, Json(json!({"left": true})))
    };
    Router::new().route(DRONE_LEAVE_PATH, post(answer))
}

fn lan(peer: &LanPeer) -> Lane {
    Lane::Lan(super::super::lane::DroneHttp::default(), peer.clone(), None)
}

/// A registry on disk holding `ids`, in slot order.
fn registry_of(ids: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let mut registry = FleetRegistry::default();
    for id in ids {
        registry.allocate(id).unwrap();
    }
    registry.persist(&path).unwrap();
    (dir, path)
}

async fn code_of(verdict: Result<Option<String>, Response>) -> String {
    let refusal = verdict.unwrap_err();
    assert_eq!(refusal.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(refusal.into_body(), 4096).await;
    let body: Value = serde_json::from_slice(&body.unwrap()).unwrap();
    body["detail"]["error"]["code"].as_str().unwrap().into()
}

#[test]
fn who_is_armed_who_is_unknown_and_who_is_gone() {
    let on = |bearer, armed| FleetMember {
        armed,
        ..member_on(A, bearer)
    };
    let cases = [
        (on(Bearer::Wifi, Some(true)), false, Standing::Armed),
        (on(Bearer::Rtl, Some(false)), true, Standing::Disarmed),
        (on(Bearer::Wifi, None), false, Standing::Unknown),
        (on(Bearer::None, None), false, Standing::NotHeard),
    ];
    for (member, lately, want) in cases {
        assert_eq!(standing(&member, false, lately), want, "{member:?}");
    }
    // Heard on the radio while no link carries it yet, and lost in flight.
    let silent = on(Bearer::None, None);
    assert_eq!(standing(&silent, true, false), Standing::Unknown);
    assert_eq!(standing(&silent, false, true), Standing::Armed);
}

#[tokio::test]
async fn only_a_drone_that_is_not_heard_can_be_forced_out() {
    let no = || Some(Asked::No("It is busy.".into()));
    let armed = || Some(Asked::Armed("The drone is armed.".into()));
    for force in [false, true] {
        let refused = |standing, asked| code_of(verdict(standing, asked, force));
        assert_eq!(refused(Standing::Armed, None).await, "E_DRONE_ARMED");
        assert_eq!(refused(Standing::Disarmed, armed()).await, "E_DRONE_ARMED");
        assert_eq!(
            refused(Standing::Unknown, armed()).await,
            "E_DRONE_STATE_UNKNOWN"
        );
        assert_eq!(
            refused(Standing::Unknown, no()).await,
            "E_DRONE_STATE_UNKNOWN"
        );
        assert_eq!(
            verdict(Standing::Unknown, Some(Asked::Left), force).unwrap(),
            None
        );
        assert_eq!(
            verdict(Standing::Disarmed, no(), force).unwrap().as_deref(),
            Some("It is busy.")
        );
    }
    let unheard = |force| verdict(Standing::NotHeard, no(), force);
    assert_eq!(code_of(unheard(false)).await, "E_DRONE_NOT_HEARD");
    assert_eq!(unheard(true).unwrap().as_deref(), Some("It is busy."));
}

#[tokio::test]
async fn a_removed_drone_that_did_not_confirm_never_shares_its_slot() {
    let (_dir, path) = registry_of(&[A]);
    let removed = keep_removal(&path, A.into(), Some(NOT_HEARD.into())).await;
    let removed = removed.unwrap();
    assert!(removed.removed && !removed.confirmed);
    assert_eq!(removed.reason.as_deref(), Some(NOT_HEARD));

    // The next drone gets another slot, and so another system id.
    let mut registry = FleetRegistry::load(&path);
    assert_eq!(registry.allocate(B), Some(2));
    registry.persist(&path).unwrap();
    let listed = super::super::compose::reserved_slots(&registry);
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].slot, listed[0].device_id.as_str()), (1, A));
    assert_eq!(listed[0].reason, NOT_HEARD);

    // The operator vouches for it; a member's slot cannot go that way.
    assert_eq!(
        change(&path, |r| r.release_reserved(2)).await.ok(),
        Some(false)
    );
    assert_eq!(
        change(&path, |r| r.release_reserved(1)).await.ok(),
        Some(true)
    );
    assert_eq!(FleetRegistry::load(&path).allocate("drone-0003"), Some(1));
}

#[tokio::test]
async fn a_confirmed_removal_frees_the_slot_at_once() {
    let (_dir, path) = registry_of(&[A, B]);
    let sent = Arc::default();
    let peer = drone_at(A, leaving(Arc::default(), Arc::clone(&sent))).await;
    let request = json!({"gs_device_id": "station-0001", "radio_key": null});
    assert_eq!(ask(&[lan(&peer)], &request).await, Asked::Left);
    assert_eq!(*sent.lock(), [request]);

    let removed = keep_removal(&path, A.into(), None).await.unwrap();
    assert!(removed.removed && removed.confirmed && removed.reason.is_none());
    let mut registry = FleetRegistry::load(&path);
    assert_eq!(registry.reserved().count(), 0);
    assert_eq!(registry.allocate("drone-0003"), Some(1));

    let again = keep_removal(&path, A.into(), None).await.unwrap();
    assert!(!again.removed && !again.confirmed);
}

#[tokio::test]
async fn a_reserved_drone_is_asked_again_until_it_confirms() {
    let (_dir, path) = registry_of(&[A, B]);
    keep_removal(&path, A.into(), Some(NOT_HEARD.into()))
        .await
        .unwrap();
    let armed = Arc::new(AtomicBool::new(true));
    let sent: Arc<parking_lot::Mutex<Vec<Value>>> = Arc::default();
    let peer = drone_at(A, leaving(Arc::clone(&armed), Arc::clone(&sent))).await;
    let round = |heard: bool| {
        let lanes: Vec<Lane> = heard.then(|| lan(&peer)).into_iter().collect();
        let path = path.clone();
        async move {
            follow_up_once(&path, &json!({}), |slot| {
                assert_eq!(slot.device_id, A, "members are left alone");
                lanes.clone()
            })
            .await;
            FleetRegistry::load(&path).is_reserved(A)
        }
    };
    assert!(round(false).await, "not heard");
    assert!(round(true).await, "armed");
    armed.store(false, Ordering::SeqCst);
    assert!(!round(true).await, "confirmed");
    assert_eq!(sent.lock().len(), 2);
    assert_eq!(FleetRegistry::load(&path).slot_of(B), Some(2));
}

#[tokio::test]
async fn a_drone_that_cannot_be_asked_says_why() {
    assert_eq!(ask(&[], &json!({})).await, Asked::No(NOT_HEARD.into()));

    // It takes only signed writes, and no radio is there to ask over.
    let (peer, _, _dir) = signing_drone(A, leaving(Arc::default(), Arc::default())).await;
    let Asked::No(why) = ask(&[lan(&peer)], &json!({})).await else {
        panic!("it cannot have left");
    };
    assert!(why.contains("signed changes"), "{why}");

    // An agent that does not know the route.
    let old = drone_at(A, Router::new()).await;
    let Asked::No(why) = ask(&[lan(&old)], &json!({})).await else {
        panic!("it cannot have left");
    };
    assert!(why.contains("404"), "{why}");
}

#[tokio::test]
async fn a_drone_on_the_radio_is_asked_there() {
    use crate::routes::gs_fleet_slot::test_drone;
    let radio = test_drone::spawn(A, Some(test_drone::SECRET)).await;
    let on_radio = FleetSlot {
        relay_secret: Some(test_drone::SECRET.into()),
        ..slot(1, A)
    };
    let lane = Lane::Radio(Arc::clone(&radio.proxy), on_radio);
    ask(&[lane], &json!({})).await;
    let seen = radio.seen.lock();
    assert_eq!((seen.len(), seen[0].status), (1, 200));
    assert_eq!(seen[0].path, DRONE_LEAVE_PATH.as_bytes());
}

#[test]
fn a_drone_lost_in_flight_counts_as_armed_for_a_while() {
    let control = FleetControl::default();
    let measured = |armed| super::super::compose::Composed {
        doc: ados_link_model::fleet_members::FleetMembers {
            members: vec![FleetMember {
                armed,
                ..member_on(A, Bearer::Rtl)
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    control.publish(measured(Some(true)));
    control.publish(measured(None));
    let now = Instant::now();
    assert!(control.armed_lately(A, now));
    assert!(!control.armed_lately(A, now + Duration::from_secs(61)));
    control.publish(measured(Some(false)));
    assert!(!control.armed_lately(A, now));
}
