//! Drones on the operator's router in the document.

use ados_net::fleet_router::{FleetRouter, RouterStation};

use super::*;
use crate::routes::gs_fleet_members::poll::WifiSaid;
use crate::routes::gs_fleet_members::router::Track;

const ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 10);

fn on_router(n: u8, device_id: &str) -> FleetSlot {
    FleetSlot {
        lan: Some(LanLink {
            addr: Ipv4Addr::new(192, 168, 50, 20 + n),
            api_key: format!("key-{device_id}"),
        }),
        ..slot(n, device_id)
    }
}

fn says(bssid: &str, signal_dbm: i32) -> Telemetry {
    Telemetry {
        wifi: WifiSaid {
            bssid: Some(bssid.into()),
            signal_dbm: Some(signal_dbm),
            tx_mbps: Some(292.5),
            retry_pct: Some(4.0),
        },
        ..said(Some(false), 1, 5_000)
    }
}

/// One drone on the hotspot, three on the router over two access points, and one
/// that stopped answering there.
fn measured(router: Option<&FleetRouter>) -> Composed {
    let slots = [
        slot(1, "drone-0001"),
        on_router(2, "drone-0002"),
        on_router(3, "drone-0003"),
        on_router(4, "drone-0004"),
        on_router(5, "drone-0005"),
    ];
    let station = StationAir {
        signal_dbm: Some(-58),
        rx_mbps: Some(390.0),
        retry_pct: Some(2.0),
    };
    let air = HashMap::from([(
        "wlan1".to_string(),
        RadioAir {
            busy_pct: Some(31.0),
            stations: Some([("02:00:00:00:00:21".to_string(), station)].into()),
        },
    )]);
    let macs = HashMap::from([(Ipv4Addr::new(192, 168, 4, 21), "02:00:00:00:00:21".into())]);
    let telemetry = HashMap::from([
        ("drone-0001".to_string(), says("02:00:00:00:00:99", -40)),
        ("drone-0002".to_string(), says("02:00:00:00:01:0A", -61)),
        ("drone-0003".to_string(), says("02:00:00:00:01:0a", -70)),
        ("drone-0004".to_string(), says("02:00:00:00:01:0b", -75)),
        ("drone-0005".to_string(), says("02:00:00:00:01:0b", -90)),
    ]);
    let now = Instant::now();
    let track = |(id, said): (&String, &Telemetry)| {
        let mut track = Track::default();
        track.answered(now, now, &said.wifi);
        (id.clone(), track)
    };
    let tracks = telemetry.iter().map(track).collect();
    compose(&Facts {
        slots: &slots,
        ids: &HashMap::new(),
        reserved: &[],
        radios: &[radio("a", Some("wlan1"))],
        router,
        air: &air,
        macs: &macs,
        on_wifi: &|id| id != "drone-0005",
        telemetry: &telemetry,
        tracks: &tracks,
        radio: &RadioFacts::default(),
        groups: None,
        video: &VideoSampler::default(),
        detections_hz: &HashMap::new(),
        policy: &FleetPolicy::default(),
        now,
    })
}

fn field(station: Result<RouterStation, String>) -> FleetRouter {
    FleetRouter {
        ssid: "Field".into(),
        station,
    }
}

#[test]
fn the_document_shows_the_router_its_access_points_and_each_drones_own_figures() {
    let router = field(Ok(RouterStation {
        iface: "eno1".into(),
        addr: ADDR,
    }));
    let doc = measured(Some(&router)).doc;
    assert_eq!(
        serde_json::to_value(&doc.router).unwrap(),
        json!({
            "addr": "192.168.50.10",
            "aps": [
                {"bssid": "02:00:00:00:01:0a", "down": 0, "drones": 2, "id": "router-02000000010a"},
                {"bssid": "02:00:00:00:01:0b", "down": 0, "drones": 1, "id": "router-02000000010b"},
            ],
            "problem": null,
            "ssid": "Field",
        })
    );
    let figures = |i: usize| {
        let m: &FleetMember = &doc.members[i];
        (m.ap_id.as_deref(), m.signal_dbm, m.rx_mbps, m.retry_pct)
    };
    // On the hotspot this station's own reading counts, not the drone's.
    assert_eq!(figures(0), (Some("a"), Some(-58), Some(390.0), Some(2.0)));
    assert_eq!(figures(1), (None, Some(-61), Some(292.5), Some(4.0)));
    assert_eq!(figures(4), (None, None, None, None), "it does not answer");
    let via: Vec<bool> = doc.members.iter().map(|m| m.via_router).collect();
    assert_eq!(via, [false, true, true, true, true]);
    let hotspot = &doc.hotspots[0];
    assert_eq!((hotspot.stations, hotspot.busy_pct), (Some(1), Some(31.0)));
}

#[test]
fn a_router_that_is_off_is_null_and_one_without_a_cable_says_so() {
    assert_eq!(measured(None).doc.router, None);
    let router = field(Err("Check the cable.".into()));
    let view = measured(Some(&router)).doc.router.unwrap();
    assert_eq!(view.addr, None);
    assert_eq!(view.problem.as_deref(), Some("Check the cable."));
}

/// A drone moved off a hotspot waits for that one to have room. On the router it
/// would wait for ever.
#[test]
fn a_drone_that_joined_the_router_waits_for_no_hotspot() {
    let control = FleetControl::default();
    let settle = |slot: FleetSlot| {
        control.settle(&FleetPolicy::default(), &[slot], &|_| true);
        control.bearers.lock().is_parked("drone-0001")
    };
    carry(&control, "drone-0001", Bearer::Rtl);
    control.bearers.lock().park("drone-0001", "a");
    assert!(settle(slot(1, "drone-0001")));
    assert!(!settle(on_router(1, "drone-0001")));
}

/// A drone that takes a while to answer, and then does not answer at all.
#[tokio::test]
async fn the_polls_keep_how_long_an_answer_took_and_that_none_came() {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let answer = move || async move {
        if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        Json(json!({"armed": false}))
    };
    let app = Router::new().route("/api/telemetry", get(answer));
    let peer = drone_at("drone-0001", app).await;
    let control = Arc::new(FleetControl::default());
    let links = ados_control_core::lan_links::LanLinks::default();
    let watch = poll::watch(peer, Arc::clone(&control), links, |_| None);
    let task = tokio::spawn(watch);
    let polls = || control.tracks().get("drone-0001").map(|track| track.polls);
    until("the first answer", || polls().is_some()).await;
    let first = polls().unwrap();
    assert!(first.round_trip(None) >= Some(Duration::from_millis(60)));
    assert!(!first.any_lost(None));
    until("the lost poll", || polls().unwrap().any_lost(None)).await;
    assert_eq!(polls().unwrap().round_trip(None), first.round_trip(None));
    task.abort();
}

/// A drone whose answers all come too late still needs to be told to send less.
#[tokio::test]
async fn a_drone_that_answers_no_poll_is_told_its_tier_while_wifi_carries_it() {
    let told = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = Arc::clone(&told);
    let app = Router::new()
        .route("/api/telemetry", get(std::future::pending::<()>))
        .route(
            "/api/video/tier",
            post(move |Json(body): Json<Value>| async move {
                log.lock().push(body);
                Json(json!({"tier": "thumb", "dual": true}))
            }),
        );
    let peer = drone_at("drone-0001", app).await;
    let control = Arc::new(FleetControl::default());
    control.set_tiers(&[("drone-0001".to_string(), VideoTier::Thumb)].into());
    let links = ados_control_core::lan_links::LanLinks::default();
    let lane = hotspot_lane(&peer, None);
    let watch = poll::watch(peer, Arc::clone(&control), links.clone(), lane);
    let task = tokio::spawn(watch);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(told.lock().is_empty(), "nothing carries it yet");
    carry(&control, "drone-0001", Bearer::Wifi);
    until("the tier", || !told.lock().is_empty()).await;
    assert!(!links.is_live("drone-0001"));
    assert_eq!(told.lock()[0]["tier"], "thumb");
    task.abort();
}
