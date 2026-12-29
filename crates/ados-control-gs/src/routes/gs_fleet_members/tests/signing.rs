//! Drones that take only signed writes, behind the agent's own LAN edge.

use std::sync::atomic::{AtomicUsize, Ordering};

use ados_control_core::auth::PairingState;
use ados_control_core::proxy_auth::ProxiedAuth;
use ados_control_core::security_state::SecurityState;
use ados_control_core::serve::{tcp_app, PeerAddr};

use super::*;
use crate::routes::gs_fleet_slot::test_drone;

/// `app` as a paired drone with request signing on serves it, and how many
/// writes reached the drone.
pub(crate) async fn signing_drone(
    device_id: &str,
    app: Router,
) -> (LanPeer, Arc<AtomicUsize>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let pairing = json!({"paired": true, "api_key": format!("key-{device_id}")});
    std::fs::write(at("pairing.json"), pairing.to_string()).unwrap();
    std::fs::write(
        at("config.yaml"),
        "security:\n  hmac_enabled: true\n  hmac_secret: a-long-enough-secret-key\n",
    )
    .unwrap();
    let security = Arc::new(SecurityState::new(at("config.yaml")));
    let edge = tcp_app(
        app,
        Arc::new(PairingState::with_path(at("pairing.json"))),
        Arc::new(ProxiedAuth::live(Arc::clone(&security))),
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            at("dashboard-pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(at(
            "mcp-token.json",
        ))),
        at("config.yaml"),
        security,
    );
    let writes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&writes);
    let counted = edge.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let write = request.method() != http::Method::GET;
            let count = Arc::clone(&count);
            async move {
                let answer = next.run(request).await;
                // One that only learnt the drone's clock is sent again.
                let again = ados_fleet_link::CHALLENGE_HEADER;
                if write && !answer.headers().contains_key(again) {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                answer
            }
        },
    ));
    // The station is another machine, not the loopback the test runs on.
    let station = PeerAddr(([192, 168, 4, 1], 40_000).into());
    let counted = counted.layer(axum::Extension(station));
    (serve_at(device_id, counted).await, writes, dir)
}

/// The handler of a write that has to be refused before it gets here.
pub(crate) async fn unreached() -> axum::http::StatusCode {
    panic!("an unsigned write got through")
}

/// The routes the station uses. The write handlers must never run.
fn api() -> Router {
    Router::new()
        .route(
            "/api/telemetry",
            get(|| async { Json(json!({"armed": false})) }),
        )
        .route(
            "/api/video/tier",
            get(|| async { Json(json!({"tier": "grid", "dual": false})) }).post(unreached),
        )
        .route("/api/v1/network/fleet-ap", post(unreached))
        .route("/api/services/ados-video/restart", post(unreached))
}

fn control_for(on_radio: bool) -> Arc<FleetControl> {
    let control = Arc::new(FleetControl::default());
    carry(&control, "drone-0001", Bearer::Wifi);
    let slots = [slot(1, "drone-0001")];
    control.settle(&FleetPolicy::default(), &slots, &|_| on_radio);
    control.set_tiers(&[("drone-0001".to_string(), VideoTier::Low)].into());
    control
}

#[tokio::test]
async fn a_signing_drone_stays_live_plays_on_and_is_asked_once() {
    let (peer, writes, _dir) = signing_drone("drone-0001", api()).await;
    let control = control_for(false);
    let links = ados_control_core::lan_links::LanLinks::default();
    let lane = hotspot_lane(&peer, None);
    let watch = poll::watch(peer.clone(), Arc::clone(&control), links.clone(), lane);
    let task = tokio::spawn(watch);
    until("its own tier", || {
        control.http.sends("drone-0001").is_some()
    })
    .await;
    // Past the retry of a refused lease.
    tokio::time::sleep(Duration::from_millis(3700)).await;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert!(links.is_live("drone-0001"), "a refusal is not a lost link");

    let member = control.member(&slot(1, "drone-0001"));
    assert_eq!(
        (member.bearer, member.tier),
        (Bearer::Wifi, VideoTier::Grid)
    );
    let note = member.link_note.unwrap();
    assert!(note.contains("accepts only signed changes"), "{note}");

    // An operator's request says why, without asking the drone again.
    let lane = hotspot_lane(&peer, None)(&control).unwrap();
    for path in [
        "/api/v1/network/fleet-ap",
        "/api/services/ados-video/restart",
    ] {
        let answer = lane.post(path, &json!({}), Duration::from_secs(2)).await;
        assert!(answer.unwrap().signs_writes(), "{path}");
    }
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    task.abort();
}

#[tokio::test]
async fn a_signing_drone_heard_on_the_radio_gets_its_writes_there() {
    let (peer, writes, _dir) = signing_drone("drone-0001", api()).await;
    let radio = test_drone::spawn("drone-0001", Some(test_drone::SECRET)).await;
    let relay = Relay {
        proxy: Arc::clone(&radio.proxy),
        slot: FleetSlot {
            relay_secret: Some(test_drone::SECRET.into()),
            ..slot(1, "drone-0001")
        },
    };
    let control = control_for(true);
    let links = ados_control_core::lan_links::LanLinks::default();
    let lane = hotspot_lane(&peer, Some(relay));
    let watch = poll::watch(peer, Arc::clone(&control), links.clone(), lane);
    let task = tokio::spawn(watch);
    let long = json!({"tier": "low", "holder": LEASE_HOLDER, "ttl_s": 120});
    until("the lease over the radio", || {
        let seen = radio.seen.lock();
        seen.iter().any(|call| {
            call.status == 200 && serde_json::from_slice::<Value>(&call.body).unwrap() == long
        })
    })
    .await;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert!(links.is_live("drone-0001"));
    let member = control.member(&slot(1, "drone-0001"));
    assert_eq!((member.tier, member.link_note), (VideoTier::Low, None));
    task.abort();
}

#[tokio::test]
async fn a_refused_key_is_not_taken_for_signing() {
    let http = lane::DroneHttp::default();
    let (peer, _writes, _dir) = signing_drone("drone-0001", api()).await;
    let ask = |peer: LanPeer| {
        let http = http.clone();
        async move {
            let wait = Duration::from_secs(2);
            let path = "/api/video/tier";
            http.call(&peer, http::Method::POST, path, Some(&json!({})), wait)
                .await
        }
    };
    let wrong = LanPeer {
        api_key: "wrong".into(),
        ..peer.clone()
    };
    assert!(!ask(wrong).await.is_ok_and(|a| a.signs_writes()));
    assert!(!http.signs("drone-0001"));
    assert!(ask(peer).await.unwrap().signs_writes());
    assert!(http.signs("drone-0001"));
    http.retain(|_| false);
    assert!(!http.signs("drone-0001"));
}
