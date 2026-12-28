use std::sync::Arc;
use std::time::Duration;

use ados_protocol::aux_mux;
use ados_protocol::mavlink::ardupilotmega::{
    MavAutopilot, MavMessage, MavType, ATTITUDE_DATA, COMMAND_LONG_DATA, HEARTBEAT_DATA,
};
use ados_protocol::mavlink::{serialize_v2, MavHeader};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::WebSocketStream;

use super::super::{handle_ws_client, WsProxyAuth};
use crate::config::MavlinkConfig;
use crate::connection::FcConnection;
use crate::fleet_lan::{Bearer, Dedupe, FleetLan};
use crate::param_cache::ParamCache;
use crate::state::VehicleState;

const SOON: Duration = Duration::from_secs(5);
const FLEET: std::ops::RangeInclusive<u8> = 1..=24;

fn frame(system_id: u8, msg: MavMessage) -> Vec<u8> {
    let header = MavHeader {
        system_id,
        component_id: 1,
        sequence: 0,
    };
    serialize_v2(header, &msg).unwrap()
}

fn heartbeat(system_id: u8, mavtype: MavType, autopilot: MavAutopilot) -> Vec<u8> {
    frame(
        system_id,
        MavMessage::HEARTBEAT(HEARTBEAT_DATA {
            mavtype,
            autopilot,
            ..Default::default()
        }),
    )
}

fn station_heartbeat() -> Vec<u8> {
    heartbeat(
        255,
        MavType::MAV_TYPE_GCS,
        MavAutopilot::MAV_AUTOPILOT_INVALID,
    )
}

/// What one drone sends, all of them the same bytes: they share a system id. A
/// ground station's heartbeat that its flight controller passes on is among it.
fn aircraft() -> [Vec<u8>; 4] {
    [
        heartbeat(
            1,
            MavType::MAV_TYPE_QUADROTOR,
            MavAutopilot::MAV_AUTOPILOT_ARDUPILOTMEGA,
        ),
        heartbeat(
            1,
            MavType::MAV_TYPE_GIMBAL,
            MavAutopilot::MAV_AUTOPILOT_INVALID,
        ),
        station_heartbeat(),
        frame(1, MavMessage::ATTITUDE(ATTITUDE_DATA::default())),
    ]
}

fn command_to(target_system: u8) -> Vec<u8> {
    frame(
        255,
        MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            target_system,
            ..Default::default()
        }),
    )
}

/// A ground station of 24 drones on its radio, all on system id 1.
struct Station {
    fc: Arc<FcConnection>,
    lan: Arc<FleetLan>,
    dedupe: Arc<std::sync::Mutex<Dedupe>>,
    radio: UdpSocket,
    at: std::net::SocketAddr,
    _dir: tempfile::TempDir,
}

async fn station() -> Station {
    let dir = tempfile::tempdir().unwrap();
    let fc = FcConnection::new(
        MavlinkConfig::default(),
        Arc::new(Mutex::new(VehicleState::default())),
        Arc::new(Mutex::new(ParamCache::new(dir.path().join("params.json")))),
    );
    let auth = WsProxyAuth::new(true, dir.path().join("pairing.json"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let served = fc.clone();
    tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            tokio::spawn(handle_ws_client(served.clone(), stream, peer, auth.clone()));
        }
    });
    let dedupe = Arc::new(std::sync::Mutex::new(Dedupe::default()));
    let lan = Arc::new(FleetLan::new(dedupe.clone()));
    let ids: Vec<String> = FLEET.map(device).collect();
    lan.set_for_test(&ids.iter().map(String::as_str).collect::<Vec<_>>());
    let radio = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = radio.local_addr().unwrap().port();
    fc.set_aux_uplink(crate::aux_uplink::spawn(port, lan.clone()))
        .await;
    let station = Station {
        fc,
        lan,
        dedupe,
        radio,
        at,
        _dir: dir,
    };
    for slot in FLEET {
        station.sends(slot, &aircraft()[0]);
    }
    station
}

fn device(slot: u8) -> String {
    format!("drone-{slot:04}")
}

impl Station {
    /// The drone on `slot` sends `frame` over the radio.
    fn sends(&self, slot: u8, frame: &[u8]) {
        let now = std::time::Instant::now();
        let mut dedupe = self.dedupe.lock().unwrap();
        dedupe.is_duplicate(slot, Bearer::Radio, frame, now);
        self.fc.inject_relayed(slot, frame.to_vec().into());
    }

    /// The next datagram that goes up: the slot it is for, or everyone's, and
    /// its frames.
    async fn on_air(&self) -> (Option<u8>, Vec<u8>) {
        let mut buf = [0u8; 2048];
        let (n, _) = timeout(SOON, self.radio.recv_from(&mut buf))
            .await
            .expect("nothing went up")
            .unwrap();
        let (_, payload) = aux_mux::decode(&buf[..n]).unwrap();
        match aux_mux::from_drone_payload(payload) {
            Some((to, _, frames)) => (Some(to.slot), frames.to_vec()),
            None => (None, payload.to_vec()),
        }
    }
}

type Client = WebSocketStream<TcpStream>;

async fn dial(station: &Station, query: &str) -> Result<Client, Error> {
    let stream = TcpStream::connect(station.at).await.unwrap();
    let url = format!("ws://{}/{query}", station.at);
    let (mut ws, _) = tokio_tungstenite::client_async(url.as_str(), stream).await?;
    // The server reads only once it is subscribed, so a Pong means it is.
    ws.send(Message::Ping(Default::default())).await?;
    while !matches!(ws.next().await, Some(Ok(Message::Pong(_)))) {}
    Ok(ws)
}

/// The next `count` frames the client is sent.
async fn frames(ws: &mut Client, count: usize) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    while got.len() < count {
        if let Message::Binary(b) = timeout(SOON, ws.next()).await.unwrap().unwrap().unwrap() {
            got.push(b.to_vec());
        }
    }
    got
}

#[tokio::test]
async fn each_of_24_clients_flies_its_own_drone_though_all_share_an_id() {
    let station = station().await;
    let mut operators = Vec::new();
    for slot in FLEET {
        let query = format!("?device={}", device(slot));
        operators.push((slot, dial(&station, &query).await.unwrap()));
    }
    let mut open = dial(&station, "").await.unwrap();
    for slot in FLEET {
        // Its roll says whose attitude it is; the ids are the same.
        let roll = f32::from(slot);
        let attitude = MavMessage::ATTITUDE(ATTITUDE_DATA {
            roll,
            ..Default::default()
        });
        for f in aircraft().iter().chain([&frame(1, attitude)]) {
            station.sends(slot, f);
        }
    }
    for (slot, client) in &mut operators {
        let got = frames(client, 5).await;
        assert_eq!(got[..4], aircraft(), "slot {slot}");
        match ados_protocol::mavlink::parse_any(&got[4]).unwrap().1 {
            MavMessage::ATTITUDE(a) => assert_eq!(a.roll, f32::from(*slot)),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(frames(&mut open, 24 * 5).await.len(), 24 * 5);

    for (slot, client) in &mut operators {
        let write = Message::Binary(command_to(1).into());
        client.send(write).await.unwrap();
        assert_eq!(station.on_air().await, (Some(*slot), command_to(1)));
    }
    // A program on the merged stream can only name the id, which is 24 drones'.
    let write = [command_to(1), station_heartbeat()].concat();
    open.send(Message::Binary(write.into())).await.unwrap();
    assert_eq!(station.on_air().await, (None, station_heartbeat()));
    assert_eq!(station.lan.refused(), 1);
}

#[tokio::test]
async fn a_command_that_names_another_id_than_the_drones_goes_nowhere() {
    let station = station().await;
    let mut client = dial(&station, "?device=drone-0003").await.unwrap();
    let write = [command_to(4), command_to(0)].concat();
    client.send(Message::Binary(write.into())).await.unwrap();
    // One without a target is for the named drone alone.
    assert_eq!(station.on_air().await, (Some(3), command_to(0)));
    assert_eq!(station.lan.refused(), 1);
}

#[tokio::test]
async fn a_session_ends_when_its_drone_leaves_the_fleet() {
    let station = station().await;
    let mut client = dial(&station, "?device=drone-0001").await.unwrap();
    // Another drone is on its slot now.
    station.lan.set_for_test(&["drone-0099"]);
    station.sends(1, &aircraft()[0]);
    let closed = async {
        while !matches!(
            client.next().await,
            None | Some(Err(_) | Ok(Message::Close(_)))
        ) {}
    };
    timeout(SOON, closed).await.expect("the session goes on");
}

#[tokio::test]
async fn an_unknown_drone_or_a_system_id_is_refused_at_the_handshake() {
    let station = station().await;
    for (query, status) in [
        ("?device=drone-0099", 404),
        ("?device=", 400),
        ("?device=drone-0001&device=drone-0002", 400),
        // Never served as the merged stream.
        ("?system=1", 400),
    ] {
        match dial(&station, query).await {
            Err(Error::Http(refused)) => assert_eq!(refused.status(), status, "{query}"),
            _ => panic!("{query} must be refused"),
        }
    }
}

#[test]
fn a_drone_serves_its_own_stream_under_its_own_name_alone() {
    let asked = |query| super::requested(Some(query), None, "drone-0001");
    assert_eq!(asked("x=1"), Ok(None));
    assert_eq!(asked("device=drone-0001"), Ok(None));
    assert_eq!(asked("device=%64rone-0001"), Ok(None));
    assert_eq!(asked("device=drone%2").unwrap_err().0, 400);
    assert_eq!(asked("device=drone-0002").unwrap_err().0, 404);
}
