use super::*;
use crate::routes::gs_fleet_bearer::air::{Cost, RadioDrone};
use crate::routes::gs_fleet_bearer::radio_tier::{self, RADIO_HOLDER};
use crate::routes::gs_fleet_bearer::Reading;
use crate::routes::gs_fleet_quality::LEASE_HOLDER;
use ados_config::fleet_policy::FleetPolicy;
use ados_groundlink::LanLink;
use ados_link_model::fleet_members::{Bearer, MemberVideo};
use ados_net::managers::RadioStatus;
use ados_protocol::radio_groups::{GroupDrone, RadioGroupStatus, RadioGroupsDoc};
use axum::routing::{get, post};
use axum::Router;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use super::air::{RadioAir, StationAir};
use super::compose::{compose, pick_video, Composed, Facts};
use super::identity::Identity;
use super::lane::{LanPeer, Lane, Relay};
use super::poll::Telemetry;
use super::radio::{RadioFacts, RadioPeer};
use super::video::VideoSampler;

mod router;
mod signing;
pub(crate) use signing::{signing_drone, unreached};

pub(crate) fn slot(slot: u8, device_id: &str) -> FleetSlot {
    FleetSlot {
        slot,
        device_id: device_id.into(),
        lan: Some(LanLink {
            addr: Ipv4Addr::new(192, 168, 4, 20 + slot),
            api_key: format!("key-{device_id}"),
        }),
        ..Default::default()
    }
}

/// Have `control` carry `device_id` on `bearer`.
fn carry(control: &FleetControl, device_id: &str, bearer: Bearer) {
    let reading = Reading {
        router: None,
        answered: (bearer == Bearer::Wifi).then_some(Duration::ZERO),
        on_radio: bearer == Bearer::Rtl,
    };
    let mut bearers = control.bearers.lock();
    bearers.retain(|id| id != device_id);
    bearers.decide(Instant::now(), device_id, &reading);
    assert_eq!(bearers.bearer(device_id), bearer);
}

/// Have the radio carry drones 1 to `count`, on one channel at `mcs`.
pub(crate) fn carried_by_radio(control: &FleetControl, count: u8, mcs: u8) {
    let drones = (1..=count).map(|slot| {
        let device_id = format!("drone-{slot:04}");
        carry(control, &device_id, Bearer::Rtl);
        RadioDrone {
            device_id,
            group: "g1".into(),
            mcs: Some(mcs),
            ..Default::default()
        }
    });
    control.set_radio(drones.collect(), Cost::default());
}

fn said(armed: Option<bool>, system_id: u8, at_ms: u64) -> Telemetry {
    Telemetry {
        armed,
        system_id: Some(system_id),
        at_ms,
        ..Default::default()
    }
}

/// A drone reached over `bearer`, with nothing else known.
pub(crate) fn member_on(device_id: &str, bearer: Bearer) -> FleetMember {
    FleetMember {
        bearer,
        ..compose::unheard(&slot(1, device_id))
    }
}

fn radio(id: &str, iface: Option<&str>) -> RadioStatus {
    let fields = json!({
        "id": id, "iface": iface, "bssid": iface.map(|i| format!("bssid-{i}")),
        "channel": 36, "width_mhz": 80, "standard": "ac", "max_stations": 15,
        "up": iface.is_some(), "error": iface.is_none().then_some("The adapter is missing."),
        "match": "",
    });
    serde_json::from_value(fields).unwrap()
}

/// The armed interlock's question: only a drone's own word that it is disarmed
/// clears it, and a drone that goes quiet in flight counts for the hold.
#[test]
fn an_armed_hotspot_drone_counts_until_it_says_disarmed_or_is_long_gone() {
    let control = FleetControl::default();
    let now = Instant::now;
    let say = |id: &str, armed| control.record_telemetry(id, said(armed, 1, 0));
    assert!(!control.any_armed(now()));
    say("drone-0001", Some(true));
    // Another drone on the same system id says it is disarmed.
    say("drone-0002", Some(false));
    assert!(control.any_armed(now()));
    // Its autopilot goes quiet, then the drone itself.
    say("drone-0001", None);
    let hold = ados_protocol::armed::judgement::LOST_ARMED_HOLD;
    assert!(control.any_armed(now() + hold / 2));
    assert!(!control.any_armed(now() + hold));
    say("drone-0001", Some(false));
    assert!(!control.any_armed(now()));
}

/// A restart of this process does not land a drone: one on the hotspot that has
/// not answered since counts as armed until it could have.
#[test]
fn after_a_restart_an_unheard_hotspot_drone_counts_as_armed() {
    let control = FleetControl::default();
    let start = Instant::now();
    assert!(!control.any_armed(start), "a drone follows no fleet");
    control.begin(start);
    assert!(control.any_armed(start), "the registry was not read yet");
    let hotspot = |n, id| FleetSlot {
        lan: Some(LanLink {
            addr: std::net::Ipv4Addr::new(192, 168, 4, 21),
            api_key: "synthetic-key".into(),
        }),
        ..slot(n, id)
    };
    let slots = [hotspot(1, "drone-0001"), hotspot(2, "drone-0002")];
    control.settle(&FleetPolicy::default(), &slots, &|_| false);
    control.publish(Composed::default());
    let say = |id: &str| control.record_telemetry(id, said(Some(false), 1, 0));
    say("drone-0001");
    assert!(control.any_armed(start), "the other one may be flying");
    say("drone-0002");
    assert!(!control.any_armed(start));
    // One that is switched off holds nothing up for long.
    let gone = [hotspot(3, "drone-0003")];
    control.settle(&FleetPolicy::default(), &gone, &|_| false);
    assert!(control.any_armed(start));
    assert!(!control.any_armed(start + Duration::from_secs(15)));
}

/// One pass over three drones: one on the hotspot, one on the radio, one gone.
#[test]
fn a_document_says_how_each_drone_is_reached_and_null_for_the_rest() {
    let slots = [
        FleetSlot {
            name: Some("Alpha".into()),
            ..slot(1, "drone-0001")
        },
        slot(2, "drone-0002"),
        slot(3, "drone-0003"),
    ];
    let station = StationAir {
        signal_dbm: Some(-58),
        rx_mbps: Some(390.0),
        retry_pct: None,
    };
    let air = HashMap::from([(
        "wlan1".to_string(),
        RadioAir {
            busy_pct: Some(31.0),
            stations: Some([("02:00:00:00:00:21".to_string(), station)].into()),
        },
    )]);
    let macs = HashMap::from([(Ipv4Addr::new(192, 168, 4, 21), "02:00:00:00:00:21".into())]);
    // Both drones answered over the hotspot once; only the first still does.
    let telemetry = HashMap::from([
        ("drone-0001".to_string(), said(Some(false), 7, 5_000)),
        ("drone-0002".to_string(), said(Some(true), 7, 1_000)),
    ]);
    let heard = RadioPeer {
        armed: Some(false),
        last_seen_ms: 4_000,
        ..Default::default()
    };
    let radio_facts = RadioFacts {
        peers: HashMap::from([("drone-0002".to_string(), heard)]),
        ..Default::default()
    };
    let group = RadioGroupStatus {
        id: "g1".into(),
        channel: 149,
        busy_pct: Some(12.0),
        drones: vec![GroupDrone::default(); 3],
        ..Default::default()
    };
    let groups = RadioGroupsDoc {
        groups: vec![group],
        ..Default::default()
    };
    let ids = HashMap::from([(
        "drone-0001".to_string(),
        Identity {
            system_id: Some(7),
            shared: false,
        },
    )]);
    let measured = compose(&Facts {
        slots: &slots,
        ids: &ids,
        reserved: &[],
        radios: &[radio("a", Some("wlan1")), radio("b", None)],
        router: None,
        air: &air,
        macs: &macs,
        on_wifi: &|id| id == "drone-0001",
        telemetry: &telemetry,
        tracks: &HashMap::new(),
        radio: &radio_facts,
        groups: Some(&groups),
        video: &VideoSampler::default(),
        detections_hz: &HashMap::new(),
        policy: &FleetPolicy::default(),
        now: Instant::now(),
    });
    let control = FleetControl::default();
    control.publish(measured);
    carry(&control, "drone-0001", Bearer::Wifi);
    carry(&control, "drone-0002", Bearer::Rtl);
    let doc = control.view().unwrap();

    let s = &doc.summary;
    assert_eq!(
        (s.drones, s.wifi, s.rtl, s.offline, s.focus_max),
        (3, 1, 1, 1, 4)
    );
    let [wifi, rtl, gone] = &doc.members[..] else {
        panic!("three members")
    };
    assert_eq!(
        (wifi.bearer, wifi.ap_id.as_deref()),
        (Bearer::Wifi, Some("a"))
    );
    assert_eq!(
        (wifi.name.as_str(), rtl.name.as_str()),
        ("Alpha", "drone-0002")
    );
    assert_eq!((wifi.signal_dbm, wifi.retry_pct), (Some(-58), None));
    assert_eq!((wifi.armed, wifi.system_id), (Some(false), Some(7)));
    // The radio's word counts now, not what the hotspot heard a while ago.
    assert_eq!(
        (rtl.bearer, rtl.armed, rtl.system_id),
        (Bearer::Rtl, Some(false), None)
    );
    assert_eq!(
        (rtl.tier, rtl.last_seen_ms),
        (VideoTier::Thumb, Some(4_000))
    );
    assert_eq!(
        (gone.bearer, gone.armed, gone.last_seen_ms),
        (Bearer::None, None, None)
    );
    assert_eq!(gone.group.as_deref(), Some("g1"));

    let [a, b] = &doc.hotspots[..] else {
        panic!("two hotspots")
    };
    assert_eq!((a.stations, a.busy_pct), (Some(1), Some(31.0)));
    // A missing adapter is listed, with nothing read from it.
    assert_eq!((b.up, b.stations, b.busy_pct), (false, None, None));
    assert!(b.error.is_some());
    let g = &doc.radio_groups[0];
    assert_eq!((g.id.as_str(), g.channel, g.drones), ("g1", 149, 3));
}

#[test]
fn a_read_shows_a_request_at_once_and_a_removed_drone_is_forgotten() {
    let control = FleetControl::default();
    assert!(control.view().is_none(), "nothing measured yet");
    let doc = FleetMembers {
        members: vec![member_on("drone-0001", Bearer::Wifi)],
        ..Default::default()
    };
    control.publish(Composed {
        doc,
        by_radio: vec![MemberVideo::default()],
        phases: vec![None],
        ..Default::default()
    });
    carry(&control, "drone-0001", Bearer::Wifi);
    control.pin("drone-0001", Some(VideoTier::Low));
    let seen = |control: &FleetControl| {
        let doc = control.view().unwrap();
        let m = &doc.members[0];
        (m.tier, m.tier_pinned, m.focus, doc.summary.focus_used)
    };
    assert_eq!(seen(&control), (VideoTier::Low, true, false, 0));
    let ttl = Duration::from_secs(30);
    let now = Instant::now();
    control
        .focus
        .lock()
        .acquire("drone-0001", "wall", ttl, 4, now);
    assert_eq!(seen(&control), (VideoTier::Main, true, true, 1));
    // The registry is what holds a fixed tier.
    let mut kept = slot(1, "drone-0001");
    kept.tier = Some(VideoTier::Thumb);
    control.settle(&FleetPolicy::default(), &[kept], &|_| false);
    assert_eq!(seen(&control), (VideoTier::Main, true, true, 1));
    assert_eq!(control.unfocused_tier("drone-0001"), Some(VideoTier::Thumb));
    let other = slot(2, "drone-0002");
    control.settle(&FleetPolicy::default(), &[other], &|_| false);
    assert_eq!(seen(&control), (VideoTier::Grid, false, false, 0));
}

#[test]
fn a_drone_taking_its_number_says_so_in_the_list() {
    let control = FleetControl::default();
    let taking = "Taking slot number 2: restarting the autopilot.";
    let read = |conflict, note: Option<&str>| {
        let member = FleetMember {
            link_note: note.map(str::to_owned),
            system_id_conflict: conflict,
            ..member_on("drone-0002", Bearer::Wifi)
        };
        control.publish(Composed {
            doc: FleetMembers {
                members: vec![member],
                ..Default::default()
            },
            by_radio: vec![MemberVideo::default()],
            phases: vec![None],
            ..Default::default()
        });
        let view = |c: &FleetControl| c.view().unwrap().members[0].link_note.clone();
        assert_eq!(view(&control), view(&control), "every read says the same");
        view(&control).unwrap_or_default()
    };
    let quiet = read(false, None);
    assert!(read(false, Some(taking)).starts_with(taking));
    let shared = read(true, Some(taking));
    assert!(
        shared.contains("on its own") && shared.contains(taking),
        "{shared}"
    );
    assert!(read(true, None).contains("off and on"));
    assert_eq!(read(false, None), quiet);
}

#[test]
fn a_fixed_tier_outlives_a_restart_and_can_be_handed_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let mut registry = FleetRegistry::default();
    registry.allocate("drone-0001").unwrap();
    registry.persist(&path).unwrap();
    let tier = || FleetRegistry::load(&path).slots().next().unwrap().tier;

    let slot = keep_tier(&path, "drone-0001", Some(VideoTier::Low)).unwrap();
    assert_eq!(slot.unwrap().tier, Some(VideoTier::Low));
    assert_eq!(tier(), Some(VideoTier::Low));
    keep_tier(&path, "drone-0001", None).unwrap();
    assert_eq!(tier(), None);
    assert!(keep_tier(&path, "drone-0009", None).unwrap().is_none());
}

#[test]
fn a_viewer_is_given_the_stream_that_has_pictures() {
    let stream = |path: &str, age: Option<u64>| MemberVideo {
        grid_path: Some(path.into()),
        last_frame_age_ms: age,
        ..Default::default()
    };
    let pick = |wifi: Option<u64>, radio: Option<u64>, bearer| {
        let mut video = stream("d01-grid", wifi);
        pick_video(&mut video, &stream("d01-rtl", radio), bearer);
        video.grid_path.unwrap()
    };
    assert_eq!(pick(Some(0), Some(0), Bearer::Wifi), "d01-grid");
    assert_eq!(pick(Some(0), Some(0), Bearer::Rtl), "d01-rtl");
    // Moved, and the next link has no picture yet.
    assert_eq!(pick(Some(500), None, Bearer::Rtl), "d01-grid");
    assert_eq!(pick(None, Some(900), Bearer::Wifi), "d01-rtl");
    // Neither has: the link that carries it names the stream to wait for.
    assert_eq!(pick(Some(9000), None, Bearer::Rtl), "d01-rtl");
    assert_eq!(pick(None, None, Bearer::Wifi), "d01-grid");
    // A station without a radio has no such path.
    let mut video = stream("d01-grid", None);
    pick_video(&mut video, &MemberVideo::default(), Bearer::Rtl);
    assert_eq!(video.grid_path.as_deref(), Some("d01-grid"));
}

/// Wait until `done`, for at most five seconds.
pub(crate) async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..250 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting: {what}");
}

/// `app` behind a drone's own check of the station's ticket: a request that
/// shows `key` reaches it as one that presents the key, any other is refused.
pub(crate) fn ticketed(app: Router, key: &str) -> Router {
    use ados_fleet_link::{refuse, Act, Arrival, Gate, Line};
    use axum::body::Body;
    let state = (Arc::new(Gate::default()), key.to_string());
    let check = |axum::extract::State((gate, key)): axum::extract::State<(Arc<Gate>, String)>,
                 request: axum::extract::Request,
                 next: axum::middleware::Next| async move {
        assert!(!request.headers().contains_key("x-ados-key"));
        let (mut request, admission) = match gate.admit(Some(&key), request) {
            Arrival::Unticketed(_) => return refuse(None, Body::empty()),
            Arrival::Refused(challenge) => return refuse(challenge, Body::empty()),
            Arrival::Admitted(request, admission) => (request.map(Body::new), admission),
        };
        if admission.act() == Act::Do {
            let key = key.parse().unwrap();
            request.headers_mut().insert("x-ados-key", key);
        }
        let method = request.method().clone();
        let line = request.extensions().get::<Line>().cloned();
        let mut answer = next.run(request).await;
        if answer.status() == http::StatusCode::SWITCHING_PROTOCOLS {
            assert!(admission.switch(&gate, &line.unwrap(), answer.headers_mut()));
            return answer;
        }
        admission.prove(&gate, &method, answer).map(Body::new)
    };
    Router::new()
        .fallback_service(app)
        .layer(axum::middleware::from_fn_with_state(state, check))
}

/// Serve `app` as a drone called `device_id` on a free local port.
pub(crate) async fn drone_at(device_id: &str, app: Router) -> LanPeer {
    serve_at(device_id, ticketed(app, &format!("key-{device_id}"))).await
}

/// The same with an app that checks the station's tickets itself.
pub(crate) async fn serve_at(device_id: &str, app: Router) -> LanPeer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, app));
    LanPeer {
        device_id: device_id.into(),
        addr,
        api_key: format!("key-{device_id}"),
    }
}

/// Serve `app` as the agent's own LAN port does.
pub(crate) async fn serve(listener: tokio::net::TcpListener, app: Router) {
    let (_stop, stopped) = tokio::sync::oneshot::channel();
    ados_control_core::serve::serve_tcp(listener, app, stopped).await;
}

/// The hotspot lane to `peer`, with the radio relay beside it if there is one.
fn hotspot_lane(peer: &LanPeer, relay: Option<Relay>) -> impl Fn(&FleetControl) -> Option<Lane> {
    let (peer, relay) = (peer.clone(), relay.map(Box::new));
    move |control| Some(Lane::Lan(control.http.clone(), peer.clone(), relay.clone()))
}

/// A drone that answers its key is live and is told its tier once; one that
/// refuses the key is not on the hotspot.
#[tokio::test]
async fn the_poll_marks_the_drone_live_and_leases_its_tier() {
    let told = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = Arc::clone(&told);
    let app = Router::new()
        .route(
            "/api/telemetry",
            get(|headers: axum::http::HeaderMap| async move {
                if headers["x-ados-key"] == "key-drone-0001" {
                    Ok(Json(json!({"armed": true, "fc_system_id": 1})))
                } else {
                    Err(StatusCode::UNAUTHORIZED)
                }
            }),
        )
        .route(
            "/api/video/tier",
            post(move |Json(body): Json<Value>| async move {
                log.lock().push(body);
                Json(json!({"tier": "grid", "dual": true}))
            }),
        );
    let peer = drone_at("drone-0001", app).await;
    let stranger = LanPeer {
        device_id: "drone-0002".into(),
        ..peer.clone()
    };
    let stranger = LanPeer {
        api_key: "wrong".into(),
        ..stranger
    };
    let control = Arc::new(FleetControl::default());
    carry(&control, "drone-0001", Bearer::Wifi);
    control.set_tiers(&[("drone-0001".to_string(), VideoTier::Low)].into());
    let links = ados_control_core::lan_links::LanLinks::default();
    let tasks = [peer, stranger].map(|p| {
        let lane = hotspot_lane(&p, None);
        tokio::spawn(poll::watch(p, Arc::clone(&control), links.clone(), lane))
    });
    until("the tier lease", || !told.lock().is_empty()).await;
    assert!(links.is_live("drone-0001"));
    assert!(!links.is_live("drone-0002"));
    assert_eq!(control.telemetry()["drone-0001"].armed, Some(true));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        *told.lock(),
        [json!({"tier": "low", "holder": LEASE_HOLDER, "ttl_s": 30})]
    );
    for task in tasks {
        task.abort();
    }
}

/// The tier lease of a drone that is only on the radio goes over the relay lane
/// with a ticket the drone accepts, once, and again when the tier changes.
#[tokio::test]
async fn a_radio_only_drone_is_leased_its_tier_over_the_relay() {
    use crate::routes::gs_fleet_slot::test_drone::{spawn, SECRET};
    let drone = spawn("drone-0001", Some(SECRET)).await;
    let control = Arc::new(FleetControl::default());
    carried_by_radio(&control, 2, 1);
    let registered = FleetSlot {
        lan: None,
        relay_secret: Some(SECRET.into()),
        ..slot(1, "drone-0001")
    };
    let proxy = Arc::clone(&drone.proxy);
    let lane = move |_: &FleetControl| Some(Lane::Radio(Arc::clone(&proxy), registered.clone()));
    let task = tokio::spawn(radio_tier::hold(
        "drone-0001".into(),
        Arc::clone(&control),
        lane,
    ));
    let sent = || -> Vec<(u16, Value)> {
        let seen = drone.seen.lock();
        seen.iter()
            .map(|s| {
                assert_eq!(s.path, b"/api/video/tier");
                (s.status, serde_json::from_slice(&s.body).unwrap())
            })
            .collect()
    };
    let body = |tier: &str| {
        let body = json!({"holder": RADIO_HOLDER, "radio": true, "tier": tier, "ttl_s": 120});
        (200, body)
    };
    until("the radio lease", || !sent().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(sent(), [body("low")]);
    // Somebody watches it, and its channel has the room.
    let ttl = Duration::from_secs(30);
    let now = Instant::now();
    control
        .focus
        .lock()
        .acquire("drone-0001", "wall", ttl, 4, now);
    control.plan_radio();
    until("the new tier", || sent().len() > 1).await;
    assert_eq!(sent(), [body("low"), body("main")]);
    task.abort();
}
