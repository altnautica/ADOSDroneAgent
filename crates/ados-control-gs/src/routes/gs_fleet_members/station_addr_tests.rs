//! Telling a drone the station's address, against drones that answer over a real
//! socket.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::Value;

use super::super::lane::Relay;
use super::super::tests::{drone_at, signing_drone, slot, until};
use super::*;
use crate::routes::gs_fleet_slot::test_drone;

const ID: &str = "drone-0001";
const FIRST: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 10);
const SECOND: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 11);

fn message(addr: Ipv4Addr) -> Value {
    json!({"gs_addr": addr, "gs_device_id": "station-0001"})
}

/// A drone's route, which refuses while `refuses` and keeps what it was sent.
fn taking(refuses: Arc<AtomicBool>, sent: Arc<Mutex<Vec<Value>>>) -> Router {
    let answer = move |Json(body): Json<Value>| async move {
        sent.lock().push(body.clone());
        if refuses.load(Ordering::SeqCst) {
            let why = json!({"error": "E_ADDRESS_NOT_HERE", "detail": "Not here."});
            return (StatusCode::CONFLICT, Json(why));
        }
        (StatusCode::OK, Json(json!({"gs_addr": body["gs_addr"]})))
    };
    Router::new().route(DRONE_STATION_PATH, post(answer))
}

/// Let `time` pass at once, and give a request that is due the time to arrive.
async fn pass(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test]
async fn a_drone_is_told_once_and_again_when_the_address_changes() {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let peer = drone_at(ID, taking(Arc::default(), Arc::clone(&sent))).await;
    let control = Arc::new(FleetControl::default());
    let follower = Arc::clone(&control);
    let task = tokio::spawn(async move {
        let lane =
            |control: &FleetControl| Some(Lane::Lan(control.http.clone(), peer.clone(), None));
        follow(ID, "station-0001", &follower, lane).await;
    });
    pass(TELL_AGAIN).await;
    assert!(sent.lock().is_empty(), "there is no address to tell");

    control.set_router_addr(Some(FIRST));
    until("the first address", || sent.lock().len() == 1).await;
    // The same address again, also after the cable was out.
    control.set_router_addr(Some(FIRST));
    control.set_router_addr(None);
    pass(TELL_AGAIN * 3).await;
    control.set_router_addr(Some(FIRST));
    pass(TELL_AGAIN * 3).await;
    assert_eq!(*sent.lock(), [message(FIRST)]);

    control.set_router_addr(Some(SECOND));
    until("the new address", || sent.lock().len() == 2).await;
    assert_eq!(*sent.lock(), [message(FIRST), message(SECOND)]);
    task.abort();
}

#[tokio::test]
async fn a_drone_that_refused_is_told_again_after_ten_seconds() {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let refuses = Arc::new(AtomicBool::new(true));
    let peer = drone_at(ID, taking(Arc::clone(&refuses), Arc::clone(&sent))).await;
    let control = Arc::new(FleetControl::default());
    control.set_router_addr(Some(FIRST));
    let follower = Arc::clone(&control);
    let task = tokio::spawn(async move {
        let lane =
            |control: &FleetControl| Some(Lane::Lan(control.http.clone(), peer.clone(), None));
        follow(ID, "station-0001", &follower, lane).await;
    });
    until("the first try", || sent.lock().len() == 1).await;
    pass(TELL_AGAIN / 2).await;
    assert_eq!(sent.lock().len(), 1, "too early");
    refuses.store(false, Ordering::SeqCst);
    pass(TELL_AGAIN / 2).await;
    until("the second try", || sent.lock().len() == 2).await;
    pass(TELL_AGAIN * 3).await;
    assert_eq!(*sent.lock(), [message(FIRST), message(FIRST)]);
    task.abort();
}

#[tokio::test]
async fn a_drone_that_takes_only_signed_writes_is_told_over_the_radio() {
    let (peer, _, _dir) = signing_drone(ID, taking(Arc::default(), Arc::default())).await;
    let radio = test_drone::spawn(ID, Some(test_drone::SECRET)).await;
    let mut registered = slot(1, ID);
    registered.relay_secret = Some(test_drone::SECRET.into());
    let relay = Box::new(Relay {
        proxy: Arc::clone(&radio.proxy),
        slot: registered,
    });
    let control = Arc::new(FleetControl::default());
    control.set_router_addr(Some(FIRST));
    let follower = Arc::clone(&control);
    let task = tokio::spawn(async move {
        let lane = |control: &FleetControl| {
            let relay = Some(relay.clone());
            Some(Lane::Lan(control.http.clone(), peer.clone(), relay))
        };
        follow(ID, "station-0001", &follower, lane).await;
    });
    until("the message over the radio", || {
        !radio.seen.lock().is_empty()
    })
    .await;
    {
        let seen = radio.seen.lock();
        assert_eq!((seen.len(), seen[0].status), (1, 200));
        assert_eq!(seen[0].path, DRONE_STATION_PATH.as_bytes());
        let body: Value = serde_json::from_slice(&seen[0].body).unwrap();
        assert_eq!(body, message(FIRST));
    }
    task.abort();
}
