//! The relay with a drone on the hotspot: a fake drone serves the pilot stream.

use ados_fleet_link::{refuse, Gate, LinkStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::*;

const KEY: &str = "synthetic-drone-key";

/// A drone's agent on the loopback.
pub(super) struct Drone {
    listener: TcpListener,
    port: u16,
    gate: Gate,
}

pub(super) type Stream = WebSocketStream<LinkStream<TcpStream>>;

impl Drone {
    pub(super) async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        Self {
            listener,
            port,
            gate: Gate::default(),
        }
    }

    /// Take the ground station's connection, which must show that it holds the
    /// key. Its first try learns the drone's clock.
    async fn accept(&self) -> Stream {
        for _ in 0..2 {
            let (tcp, _) = tokio::time::timeout(LIMIT, self.listener.accept())
                .await
                .expect("the ground station did not dial")
                .unwrap();
            let (tcp, line) = LinkStream::drone(tcp);
            #[allow(clippy::result_large_err)]
            let check = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
                let path = req.uri().path();
                assert_eq!(path, "/api/v1/pilot/stream");
                assert!(!req.headers().contains_key("x-ados-key"));
                match self.gate.check(KEY, req.method(), path, req.headers()) {
                    Ok(admission) => {
                        assert!(admission.switch(&self.gate, &line, resp.headers_mut()));
                        Ok(resp)
                    }
                    Err(challenge) => Err(refuse(challenge, None)),
                }
            };
            if let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, check).await {
                return ws;
            }
        }
        panic!("the ground station did not show the key");
    }

    async fn assert_not_dialled(&self) {
        let got = tokio::time::timeout(QUIET, self.listener.accept()).await;
        assert!(got.is_err(), "the ground station dialled");
    }
}

/// The drone's state, as its own pilot stream sends it.
async fn state(ws: &mut Stream, n: u32) {
    let frame = json!({"kind": "pilot", "ts_ms": 1, "data": {"owner": "pilot", "n": n}});
    ws.send(Message::text(frame.to_string())).await.unwrap();
}

/// The next frame the ground station sent the drone.
async fn frame(ws: &mut Stream) -> Value {
    loop {
        let msg = tokio::time::timeout(LIMIT, ws.next())
            .await
            .expect("no frame for the drone")
            .unwrap()
            .unwrap();
        if let Message::Text(t) = msg {
            return serde_json::from_str(&t).unwrap();
        }
    }
}

/// A station with drone 1 on the hotspot, and `extra` more drones that are only on the radio.
pub(super) async fn station(drone: &Drone, extra: u8) -> Bench {
    let mut b = Bench::silent(1 + extra, drone.port).await;
    b.registry.entry_mut(&device(1)).unwrap().lan = Some(LanLink {
        addr: std::net::Ipv4Addr::LOCALHOST,
        api_key: KEY.into(),
    });
    b.relay.roster.set_fleet(&b.registry);
    b.relay.roster.set_members(Some(&table(vec![member(1)])));
    for slot in 2..=1 + extra {
        b.peers.observe_system_id(slot, 1);
    }
    b
}

/// A subscriber of drone 1 whose leg is open.
pub(super) async fn open(b: &Bench, drone: &Drone) -> (Client, Stream) {
    let mut c = b.subscriber(Some(1)).await;
    let mut ws = drone.accept().await;
    state(&mut ws, 0).await;
    assert_eq!(c.next().await["n"], 0);
    (c, ws)
}

#[tokio::test]
async fn subscribing_opens_the_leg_and_frames_take_it_alone() {
    let drone = Drone::new().await;
    let b = station(&drone, 1).await;
    drone.assert_not_dialled().await;
    // The drone is heard on the radio as well.
    b.peers.observe_system_id(1, 1);
    let (mut c, mut ws) = open(&b, &drone).await;
    c.send(input(1, Some(1))).await;
    let got = frame(&mut ws).await;
    assert_eq!((&got["op"], &got["sid"]), (&json!("input"), &json!("t1")));
    // Its trimmed state off the radio would only repeat the fuller one.
    b.radio_state(1);
    c.assert_quiet().await;
    b.assert_radio_quiet().await;
    // A frame for the drone on the radio goes there.
    c.send(input(2, Some(2))).await;
    assert_eq!(b.datagram().await.0, 2);
}

#[tokio::test]
async fn an_action_is_answered_with_the_drones_own_verdict() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let (mut c, mut ws) = open(&b, &drone).await;
    c.send(action("arm", "a7", Some(1))).await;
    let asked = frame(&mut ws).await;
    assert_eq!(
        (&asked["name"], &asked["id"]),
        (&json!("arm"), &json!("a7"))
    );
    c.assert_quiet().await;
    let verdict = json!({"kind": "action_result", "name": "arm", "id": "a7", "ok": false,
        "err": "not_ready:gps"});
    ws.send(Message::text(verdict.to_string())).await.unwrap();
    let r = c.next().await;
    assert_eq!(
        (&r["ok"], &r["err"]),
        (&json!(false), &json!("not_ready:gps"))
    );
}

#[tokio::test]
async fn a_one_shot_action_opens_the_leg_itself() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let mut c = b.client().await;
    c.send(action("land", "a1", None)).await;
    let mut ws = drone.accept().await;
    state(&mut ws, 0).await;
    assert_eq!(frame(&mut ws).await["name"], "land");
}

#[tokio::test]
async fn a_lost_leg_says_that_nobody_knows_and_never_sends_it_later() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let (mut c, mut ws) = open(&b, &drone).await;
    c.send(action("arm", "a7", Some(1))).await;
    frame(&mut ws).await;
    drop(ws);
    let r = c.next().await;
    assert_eq!(
        (&r["ok"], &r["err"]),
        (&json!(false), &json!("delivery_unknown"))
    );
    // Sticks while the leg is down are counted, not kept.
    let before = b.unsent();
    for seq in 1..=20 {
        c.send(input(seq, Some(1))).await;
    }
    while b.unsent() < before + 20 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut ws = drone.accept().await;
    state(&mut ws, 1).await;
    assert_eq!(c.next().await["n"], 1);
    c.send(input(99, Some(1))).await;
    assert_eq!(frame(&mut ws).await["seq"], 99);
}

#[tokio::test]
async fn a_silent_drone_is_asked_over_the_radio() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let (mut c, _ws) = open(&b, &drone).await;
    // The socket stays open; the drone says nothing more on it.
    tokio::time::sleep(Duration::from_millis(1700)).await;
    let r = c.act(Some(1)).await;
    assert_eq!(r["err"], "delivery_unknown");
    assert_eq!(b.datagram().await.0, 1);
    // Heard on the radio, the same surface goes on there.
    b.peers.observe_system_id(1, 1);
    let sent = c.send(input(5, Some(1))).await;
    assert_eq!(b.datagram().await, (1, sent));
}

#[tokio::test]
async fn a_leg_opens_and_stays_whatever_the_table_says() {
    let drone = Drone::new().await;
    let b = station(&drone, 1).await;
    // The control service restarts: no table, and the registry is enough.
    b.relay.roster.set_members(None);
    let (mut c, mut ws) = open(&b, &drone).await;
    c.send(input(1, Some(1))).await;
    assert_eq!(frame(&mut ws).await["seq"], 1);
    b.relay.roster.set_members(Some(&table(vec![member(1)])));
    // Drone 2 comes up on the radio with drone 1's id: each keeps its own.
    b.peers.observe_system_id(2, 1);
    for name in ["arm", "takeoff"] {
        c.send(action(name, "a1", Some(1))).await;
        assert_eq!(frame(&mut ws).await["name"], name);
    }
    b.assert_radio_quiet().await;
    let mut other = b.client().await;
    other.send(action("pause", "a1", Some(2))).await;
    assert_eq!(b.obey().await.0, 2);
    assert_eq!(other.next().await["ok"], true);
}

/// Every drone on one system id, every one flown at once over the hotspot by its
/// own operator, with the fleet table lost in the middle.
#[tokio::test]
async fn a_whole_fleet_on_one_id_is_flown_at_once() {
    const FLEET: u8 = 24;
    let agents = Drone::new().await;
    let mut b = Bench::silent(FLEET, agents.port).await;
    for slot in 1..=FLEET {
        b.registry.entry_mut(&device(slot)).unwrap().lan = Some(LanLink {
            addr: std::net::Ipv4Addr::LOCALHOST,
            api_key: KEY.into(),
        });
    }
    b.relay.roster.set_fleet(&b.registry);
    b.relay
        .roster
        .set_members(Some(&table((1..=FLEET).map(member).collect())));
    // The drones share one address here, so they are dialled one by one.
    let (mut operators, mut drones) = (Vec::new(), Vec::new());
    for slot in 1..=FLEET {
        let mut c = b.subscriber(Some(slot)).await;
        let mut ws = agents.accept().await;
        state(&mut ws, slot.into()).await;
        assert_eq!(c.next().await["n"], slot);
        operators.push((slot, c));
        drones.push((slot, ws));
    }
    // Every leg stays open while the others are flown.
    for (_, ws) in &mut drones {
        state(ws, 0).await;
    }
    for (_, c) in &mut operators {
        assert_eq!(c.next().await["n"], 0);
    }
    for round in 0..2 {
        for name in ["arm", "takeoff"] {
            for (slot, c) in &mut operators {
                c.send(action(name, &format!("r{round}"), Some(*slot)))
                    .await;
                c.send(input(round, Some(*slot))).await;
            }
            for (slot, ws) in &mut drones {
                for _ in 0..2 {
                    let got = frame(ws).await;
                    assert_eq!(got["target_device"], device(*slot), "{got}");
                }
                state(ws, 100 + u32::from(*slot)).await;
            }
            for (slot, c) in &mut operators {
                assert_eq!(c.next().await["n"], 100 + u32::from(*slot));
            }
        }
        b.relay.roster.set_members(None);
    }
    b.assert_radio_quiet().await;
}

#[tokio::test]
async fn a_removed_drone_or_a_new_key_closes_the_leg() {
    let drone = Drone::new().await;
    let mut b = station(&drone, 0).await;
    let (_c, mut ws) = open(&b, &drone).await;
    // The registry read again unchanged keeps the connection.
    b.relay.roster.set_fleet(&b.registry);
    drone.assert_not_dialled().await;
    b.registry.release(&device(1));
    b.relay.roster.set_fleet(&b.registry);
    let end = tokio::time::timeout(LIMIT, ws.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(Message::Text(_)))), "{end:?}");
}

#[tokio::test]
async fn a_drone_that_stops_reading_gets_nothing_old_afterwards() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let (mut c, mut ws) = open(&b, &drone).await;
    // The drone still talks, so only the write can tell that it takes nothing.
    let talking = tokio::spawn(async move {
        loop {
            let frame = json!({"kind": "keepalive", "ts_ms": 1});
            if ws.send(Message::text(frame.to_string())).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    // Fill the socket, then keep the sticks coming.
    let mut big = action("pause", "big", Some(1));
    big["args"] = json!({"pad": "x".repeat(200_000)});
    let mut seq = 0;
    while b.relay.roster.route(&device(1)).unwrap().link.is_some() {
        seq += 1;
        assert!(seq < 200, "the stuck link was kept");
        c.send(big.clone()).await;
        c.send(input(seq, Some(1))).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut ws = drone.accept().await;
    talking.abort();
    state(&mut ws, 1).await;
    while c.next().await["op"] != "state" {}
    c.send(input(9999, Some(1))).await;
    // An action given while the leg came back may be first; no old stick is.
    let mut got = frame(&mut ws).await;
    while got["op"] == "action" {
        got = frame(&mut ws).await;
    }
    assert_eq!(got["seq"], 9999);
}
