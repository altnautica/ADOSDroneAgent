use std::collections::BTreeSet;

use super::*;

mod handover;
mod shared_ids;

use ados_fleet_link::{refuse, Gate, LinkStream};
use ados_protocol::aux_mux::{self, AuxChannel};
use ados_protocol::mavlink::ardupilotmega::{
    MavAutopilot, MavCmd, MavMessage, MavType, COMMAND_LONG_DATA, HEARTBEAT_DATA,
};
use ados_protocol::mavlink::{serialize_v2, sys_comp, MavHeader};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

const SOON: Duration = Duration::from_secs(5);
/// Long enough for a frame that should not come to have come.
const QUIET: Duration = Duration::from_millis(300);

fn frame(system_id: u8, sequence: u8, msg: &MavMessage) -> Vec<u8> {
    let header = MavHeader {
        system_id,
        component_id: 1,
        sequence,
    };
    serialize_v2(header, msg).unwrap()
}

fn vehicle_heartbeat(system_id: u8, sequence: u8) -> Vec<u8> {
    let data = HEARTBEAT_DATA {
        mavtype: MavType::MAV_TYPE_QUADROTOR,
        autopilot: MavAutopilot::MAV_AUTOPILOT_ARDUPILOTMEGA,
        ..Default::default()
    };
    frame(system_id, sequence, &MavMessage::HEARTBEAT(data))
}

fn gcs_heartbeat() -> Vec<u8> {
    let data = HEARTBEAT_DATA {
        mavtype: MavType::MAV_TYPE_GCS,
        autopilot: MavAutopilot::MAV_AUTOPILOT_INVALID,
        ..Default::default()
    };
    frame(255, 0, &MavMessage::HEARTBEAT(data))
}

fn arm(target_system: u8) -> Vec<u8> {
    let data = COMMAND_LONG_DATA {
        target_system,
        target_component: 1,
        command: MavCmd::MAV_CMD_COMPONENT_ARM_DISARM,
        param1: 1.0,
        ..Default::default()
    };
    frame(255, 0, &MavMessage::COMMAND_LONG(data))
}

/// A drone's MAVLink WebSocket, which wants a ticket made with `key` on the
/// handshake and proves its answer with it. A 5 Hz heartbeat of `system_id` runs
/// while a client is connected.
struct FakeDrone {
    endpoint: Endpoint,
    /// The frames the drone was sent.
    received: mpsc::UnboundedReceiver<Vec<u8>>,
}

async fn fake_drone(system_id: u8, key: &'static str) -> FakeDrone {
    let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint {
        mavlink: ws.local_addr().unwrap(),
        api_key: key.to_owned(),
    };
    let (tx, received) = mpsc::unbounded_channel();
    let gate = Arc::new(Gate::default());
    tokio::spawn(async move {
        while let Ok((stream, _)) = ws.accept().await {
            let (gate, tx) = (gate.clone(), tx.clone());
            tokio::spawn(serve_mavlink(stream, system_id, key, gate, tx));
        }
    });
    FakeDrone { endpoint, received }
}

#[allow(clippy::result_large_err)]
async fn serve_mavlink(
    stream: tokio::net::TcpStream,
    system_id: u8,
    key: &'static str,
    gate: Arc<Gate>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
) {
    let (stream, line) = LinkStream::drone(stream);
    let opened =
        tokio_tungstenite::accept_hdr_async(stream, |req: &Request, mut res: Response| match gate
            .check(key, req.method(), req.uri().path(), req.headers())
        {
            Ok(admission) => {
                assert!(admission.switch(&gate, &line, res.headers_mut()));
                Ok(res)
            }
            Err(challenge) => Err(refuse(challenge, None)),
        });
    let Ok(ws) = opened.await else { return };
    let (mut write, mut read) = ws.split();
    let mut beat = tokio::time::interval(Duration::from_millis(200));
    let mut sequence = 0u8;
    loop {
        tokio::select! {
            _ = beat.tick() => {
                sequence = sequence.wrapping_add(1);
                let hb = vehicle_heartbeat(system_id, sequence);
                if write.send(Message::Binary(hb.into())).await.is_err() {
                    return;
                }
            }
            msg = read.next() => match msg {
                Some(Ok(Message::Binary(b))) => {
                    for f in Frames::new(&b) {
                        let _ = tx.send(f.to_vec());
                    }
                }
                Some(Ok(_)) => {}
                _ => return,
            },
        }
    }
}

fn ground() -> Arc<Ground> {
    let state = Arc::new(tokio::sync::Mutex::new(
        crate::state::VehicleState::default(),
    ));
    let params = Arc::new(tokio::sync::Mutex::new(
        crate::param_cache::ParamCache::default_path(),
    ));
    Arc::new(Ground {
        fc: FcConnection::new(crate::config::MavlinkConfig::default(), state, params),
        relayed: Arc::default(),
        counters: IngestCounters::default(),
        dedupe: Arc::default(),
    })
}

fn device(slot: u8) -> String {
    format!("drone-{slot:04}")
}

fn member(slot: u8, key: &str) -> Member {
    Member {
        slot,
        device_id: device(slot),
        lan: Some(Lan {
            addr: std::net::Ipv4Addr::LOCALHOST,
            api_key: key.into(),
        }),
    }
}

/// Put the drone on `slot` in the fleet, with this link on the hotspot or none.
fn add(lan: &FleetLan, slot: u8, wifi: Option<Attached>) -> DroneAddress {
    let address = DroneAddress::new(slot, &device(slot));
    let mut member = member(slot, "k");
    member.lan = member.lan.filter(|_| wifi.is_some());
    let drone = Drone {
        member,
        address,
        wifi,
    };
    locked(&lan.drones).insert(slot, drone);
    address
}

fn link(lan: &FleetLan, slot: u8) -> Arc<Link> {
    let drones = locked(&lan.drones);
    drones[&slot].wifi.as_ref().unwrap().link.clone()
}

/// A ground station with a link to each of `drones`, in slots 1 and up.
fn station(ground: &Arc<Ground>, drones: &[&Endpoint]) -> Arc<FleetLan> {
    let lan = Arc::new(FleetLan::new(ground.dedupe.clone()));
    for (slot, endpoint) in (1u8..).zip(drones) {
        let attached = attach(slot, (*endpoint).clone(), ground);
        add(&lan, slot, Some(attached));
    }
    lan
}

/// Wait until the vehicles heard on the links are exactly `ids`, in slot order.
async fn heard(lan: &FleetLan, ids: &[Option<u8>]) {
    let all = async {
        loop {
            let status = lan.status();
            let links = status["links"].as_array().unwrap().iter();
            let now: Vec<Option<u8>> = links
                .map(|l| {
                    let id = l["system_id"].as_u64().map(|id| id as u8);
                    id.filter(|_| l["connected"] == true)
                })
                .collect();
            if now == ids {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(SOON, all).await.expect("every link comes up");
}

#[tokio::test]
async fn a_command_reaches_the_drone_it_names_and_no_other() {
    let ground = ground();
    let mut published = ground.fc.subscribe();
    let (mut one, mut two) = (fake_drone(1, "k1").await, fake_drone(2, "k2").await);
    let lan = station(&ground, &[&one.endpoint, &two.endpoint]);
    heard(&lan, &[Some(1), Some(2)]).await;

    // Both vehicles are on the fan-out every client of this node reads.
    let mut systems = BTreeSet::new();
    while systems.len() < 2 {
        let f = timeout(SOON, published.recv()).await.unwrap().unwrap();
        systems.insert(sys_comp(&f.bytes).unwrap().0);
    }
    assert_eq!(systems, BTreeSet::from([1, 2]));

    assert!(
        lan.route(None, arm(2)).is_empty(),
        "the radio does not repeat it"
    );
    assert_eq!(
        timeout(SOON, two.received.recv()).await.unwrap(),
        Some(arm(2))
    );

    // A command that names nobody, and one that names no drone of this fleet, go
    // nowhere.
    let mut rest = arm(0);
    rest.extend(arm(7));
    assert!(lan.route(None, rest).is_empty());
    assert_eq!(lan.refused(), 2);
    // A heartbeat is for everyone, on every link.
    assert_eq!(lan.route(None, gcs_heartbeat()), [(None, gcs_heartbeat())]);
    assert_eq!(
        timeout(SOON, one.received.recv()).await.unwrap(),
        Some(gcs_heartbeat()),
        "nothing before it reached drone 1"
    );
    assert_eq!(
        timeout(SOON, two.received.recv()).await.unwrap(),
        Some(gcs_heartbeat())
    );
}

#[tokio::test]
async fn a_drone_on_both_links_is_published_once_and_commanded_over_wifi() {
    let ground = ground();
    let one = fake_drone(1, "k1").await;
    let lan = station(&ground, &[&one.endpoint]);
    heard(&lan, &[Some(1)]).await;
    assert!(lan.route(None, arm(1)).is_empty());

    // The radio's copy of a heartbeat the hotspot already delivered.
    let copy = vehicle_heartbeat(1, 1);
    assert!(locked(&ground.dedupe).is_duplicate(
        1,
        Bearer::Radio,
        &copy,
        std::time::Instant::now()
    ));

    assert_eq!(lan.status()["links"][0]["carrier"], "wifi");
}

/// Two drones on one system id, each with a client of its own, and a third-party
/// program that can only name the id.
#[tokio::test]
async fn two_drones_on_one_id_are_commanded_each_on_its_own_link() {
    let ground = ground();
    let (mut one, mut two) = (fake_drone(1, "k1").await, fake_drone(1, "k2").await);
    let lan = station(&ground, &[&one.endpoint, &two.endpoint]);
    // A third has only the radio, and uses the same id.
    let third = add(&lan, 3, None);
    let now = std::time::Instant::now();
    locked(&ground.dedupe).is_duplicate(3, Bearer::Radio, &vehicle_heartbeat(1, 0), now);
    heard(&lan, &[Some(1), Some(1)]).await;

    let radio = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let uplink = crate::aux_uplink::spawn(radio.local_addr().unwrap().port(), lan.clone());
    assert!(uplink.send(&arm(1), None));
    assert!(uplink.send(&arm(1), lan.address_of("drone-0002")));
    assert!(uplink.send(&arm(1), Some(third)));

    // On the air there is only the third one's, with its address.
    let mut buf = [0u8; 2048];
    let (n, _) = timeout(SOON, radio.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let (channel, payload) = aux_mux::decode(&buf[..n]).unwrap();
    assert_eq!(channel, AuxChannel::ToDrone);
    assert_eq!(
        aux_mux::from_drone_payload(payload),
        Some((third, AuxChannel::Mavlink, &arm(1)[..]))
    );
    let got = timeout(SOON, two.received.recv()).await.unwrap();
    assert_eq!(got, Some(arm(1)));
    assert!(timeout(QUIET, one.received.recv()).await.is_err());
    assert_eq!(uplink.blocked_sysid_conflict(), 1, "the program's");
}

#[tokio::test]
async fn a_hung_drone_does_not_hold_up_another() {
    let ground = ground();
    // Accepts connections and never answers.
    let hung = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hung_at = hung.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = hung.accept().await {
            held.push(stream);
        }
    });
    let hung = Endpoint {
        mavlink: hung_at,
        api_key: "k1".into(),
    };
    let mut two = fake_drone(2, "k2").await;
    let lan = station(&ground, &[&hung, &two.endpoint]);
    heard(&lan, &[None, Some(2)]).await;

    // More than the hung drone's queue holds, and it still takes no time.
    let chunk = arm(2);
    let to = lan.address_of("drone-0002");
    timeout(SOON, async {
        for _ in 0..50 {
            assert!(lan.route(to, chunk.clone()).is_empty());
            assert_eq!(two.received.recv().await.as_ref(), Some(&chunk));
        }
    })
    .await
    .expect("drone 2 is served at once");
}

#[tokio::test]
async fn a_wrong_key_opens_no_link() {
    let ground = ground();
    let mut one = fake_drone(1, "k1").await;
    one.endpoint.api_key = "other".into();
    let lan = station(&ground, &[&one.endpoint]);
    tokio::time::sleep(QUIET).await;
    assert_eq!(lan.status()["links"][0]["connected"], false);
    // The radio still carries it, whether or not it hears the drone.
    let to = lan.address_of("drone-0001");
    assert_eq!(lan.route(to, arm(1)), [(to, arm(1))]);
}

#[tokio::test]
async fn the_links_follow_the_registry() {
    let ground = ground();
    let lan = FleetLan::new(ground.dedupe.clone());
    let of = |slot: u8| {
        let drones = locked(&lan.drones);
        let wifi = drones.get(&slot)?.wifi.as_ref()?;
        Some(Arc::as_ptr(&wifi.link))
    };

    lan.reconcile(vec![member(1, "a"), member(2, "b")], &ground);
    let (first, second) = (of(1).unwrap(), of(2).unwrap());
    let _held = link(&lan, 2);
    let two = lan.address_of("drone-0002").unwrap();
    lan.reconcile(vec![member(1, "a"), member(2, "new")], &ground);
    assert_eq!(of(1), Some(first), "an unchanged drone keeps its link");
    assert_ne!(of(2), Some(second), "a new key is a new link");
    assert!(lan.has(two));
    // Its slot is another drone's now: nothing meant for it goes there.
    let mut other = member(2, "c");
    other.device_id = "drone-0009".into();
    lan.reconcile(vec![member(1, "a"), other], &ground);
    assert!(!lan.has(two));
    assert!(lan.route(Some(two), arm(0)).is_empty());
    assert_eq!(lan.refused(), 1);
    lan.reconcile(vec![member(1, "a")], &ground);
    assert_eq!(of(2), None);
}
