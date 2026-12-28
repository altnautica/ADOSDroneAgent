use ados_link_model::fleet_members::{FleetMember, FleetMembers};
use ados_protocol::aux_mux;
use ados_protocol::node_status::NodeStatus;
use serde_json::{json, Value};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, UdpSocket, UnixStream};
use tokio::sync::{mpsc, watch};

use super::client::forward_states;
use super::*;
use crate::fleet::LanLink;

mod fallback;
mod hotspot;

const LIMIT: Duration = Duration::from_secs(5);
/// Long enough for a datagram or a state that should not come.
const QUIET: Duration = Duration::from_millis(100);

/// The relay on a socket, with the radio's uplink port in the test's hands.
struct Bench {
    dir: tempfile::TempDir,
    relay: Arc<PilotRelay>,
    peers: AuxPeerCache,
    registry: FleetRegistry,
    radio: Arc<UdpSocket>,
    shutdown: Shutdown,
}

impl Bench {
    /// A station whose drones 1..=`drones` are registered and heard on the
    /// radio, every one with its autopilot on the factory system id.
    async fn new(drones: u8) -> Self {
        let bench = Self::silent(drones, 0).await;
        for slot in 1..=drones {
            bench.peers.observe_system_id(slot, 1);
        }
        bench
    }

    /// The same with no drone heard; `port` is where a hotspot drone answers.
    async fn silent(drones: u8, port: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let radio = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let out = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        out.connect(radio.local_addr().unwrap()).await.unwrap();
        // Accept only the relay's egress: another test's stray datagram to a
        // reused ephemeral port must not land here.
        radio.connect(out.local_addr().unwrap()).await.unwrap();
        let peers = AuxPeerCache::new();
        let counters = AuxCounters::new();
        let (state, _) = broadcast::channel(STATE_QUEUE);
        let roster = Roster::new(peers.clone(), state.clone(), counters.clone()).with_port(port);
        let relay = Arc::new(PilotRelay::with_roster(
            Some(AuxEgress::connected_for_test(out)),
            roster,
            state,
            counters,
        ));
        let mut registry = FleetRegistry::default();
        for slot in 1..=drones {
            assert_eq!(registry.allocate(&device(slot)), Some(slot));
        }
        relay.roster.set_fleet(&registry);
        let shutdown = Shutdown::new();
        let path = dir.path().join("pilot.sock");
        {
            let (relay, shutdown) = (relay.clone(), shutdown.clone());
            tokio::spawn(async move {
                while !shutdown.is_fired() {
                    relay.settle().await;
                    tokio::time::sleep(SETTLE_INTERVAL).await;
                }
            });
        }
        {
            let (relay, path, shutdown) = (relay.clone(), path.clone(), shutdown.clone());
            tokio::spawn(async move { serve(relay, &path, shutdown).await });
        }
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Self {
            dir,
            relay,
            peers,
            registry,
            radio: Arc::new(radio),
            shutdown,
        }
    }

    async fn client(&self) -> Client {
        let stream = UnixStream::connect(self.dir.path().join("pilot.sock"))
            .await
            .unwrap();
        let (rd, wr) = stream.into_split();
        Client { rd, wr }
    }

    /// A client whose subscription for `target` is in place.
    async fn subscriber(&self, target: Option<u8>) -> Client {
        let before = self.relay.state.receiver_count();
        let mut c = self.client().await;
        c.subscribe(target).await;
        while self.relay.state.receiver_count() == before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        c
    }

    /// The next datagram on the radio: the slot it is addressed to, and the
    /// body.
    async fn datagram(&self) -> (u8, Vec<u8>) {
        let mut buf = [0u8; 2048];
        let n = tokio::time::timeout(LIMIT, self.radio.recv(&mut buf))
            .await
            .expect("nothing went up the radio")
            .unwrap();
        let (channel, inner) = aux_mux::decode(&buf[..n]).unwrap();
        assert_eq!(channel, AuxChannel::ToDrone);
        let (to, channel, body) = aux_mux::from_drone_payload(inner).unwrap();
        assert_eq!(channel, AuxChannel::Pilot);
        assert_eq!(to, DroneAddress::new(to.slot, &device(to.slot)));
        (to.slot, body.to_vec())
    }

    async fn assert_radio_quiet(&self) {
        let mut buf = [0u8; 2048];
        let got = tokio::time::timeout(QUIET, self.radio.recv(&mut buf)).await;
        assert!(got.is_err(), "a datagram went up the radio");
    }

    /// The drone on `slot` sends its state down the radio.
    fn radio_state(&self, slot: u8) {
        let body = pilot::encode_op("state", &json!({ "from": slot })).unwrap();
        let mut down = vec![1];
        down.extend(&body);
        self.relay.deliver(slot, &down);
    }

    /// The drone on `slot` says in its state what became of the action `id`.
    fn radio_echo(&self, slot: u8, echo: Value) {
        let body = pilot::encode_op("state", &json!({ "actions": [echo] })).unwrap();
        self.relay.deliver(slot, &[&[1], &body[..]].concat());
    }

    /// The drone the next datagram is for carries out the action in it.
    async fn obey(&self) -> (u8, Vec<u8>) {
        let (slot, body) = self.datagram().await;
        let (op, action) = pilot::peek_op(&body).unwrap();
        assert_eq!(op, "action");
        let id = serde_json::to_value(action).unwrap()["id"].take();
        self.radio_echo(slot, json!({"id": id, "ok": true}));
        (slot, body)
    }

    fn unsent(&self) -> u64 {
        self.relay.counters.snapshot().pilot_frames_unsent
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.shutdown.trigger();
    }
}

struct Client {
    rd: OwnedReadHalf,
    wr: OwnedWriteHalf,
}

impl Client {
    async fn send(&mut self, frame: Value) -> Vec<u8> {
        let (_, body) = pilot::json_to_request_body(&frame).unwrap();
        pilot::write_msg(&mut self.wr, &body).await.unwrap();
        body
    }

    async fn subscribe(&mut self, target: Option<u8>) {
        self.send(json!({"op": "subscribe", "target_device": target.map(device)}))
            .await;
    }

    async fn next(&mut self) -> Value {
        let body = tokio::time::timeout(LIMIT, pilot::read_msg(&mut self.rd))
            .await
            .expect("no message for the client")
            .unwrap()
            .unwrap();
        serde_json::to_value(pilot::peek_op(&body).unwrap().1).unwrap()
    }

    async fn assert_quiet(&mut self) {
        let got = tokio::time::timeout(QUIET, pilot::read_msg(&mut self.rd)).await;
        assert!(got.is_err(), "the client got a message");
    }

    /// Send an action and return its answer.
    async fn act(&mut self, target: Option<u8>) -> Value {
        self.send(action("pause", "a1", target)).await;
        self.next().await
    }
}

fn device(slot: u8) -> String {
    format!("drone-{slot:04}")
}

fn action(name: &str, id: &str, target: Option<u8>) -> Value {
    json!({"op": "action", "name": name, "src": "mc", "sid": "t1", "id": id, "target_device": target.map(device)})
}

fn input(seq: u32, target: Option<u8>) -> Value {
    json!({"op": "input", "src": "mc", "sid": "t1", "session": 3, "seq": seq, "t_ms": 5,
        "axes": [0.0, 0.5, 0.0, 0.0], "buttons": 0, "target_device": target.map(device)})
}

fn member(slot: u8) -> FleetMember {
    serde_json::from_value(json!({
        "ap_id": null, "armed": null, "battery_pct": null, "bearer": "wifi", "detections_hz": null,
        "device_id": device(slot), "focus": false, "group": null, "last_seen_ms": null,
        "link_note": null, "moving": false, "name": "", "retry_pct": null, "rx_mbps": null, "signal_dbm": null, "slot": slot,
        "system_id": 1, "system_id_conflict": true, "tier": "grid",
        "tier_pinned": false,
        "via_router": false,
        "video": {"grid_kbps": null, "grid_path": null, "last_frame_age_ms": null,
                  "main_kbps": null, "main_path": null},
    }))
    .unwrap()
}

fn table(members: Vec<FleetMember>) -> FleetMembers {
    FleetMembers {
        members,
        ..Default::default()
    }
}

#[tokio::test]
async fn with_several_drones_an_unnamed_action_is_refused_and_nothing_is_sent() {
    let b = Bench::new(2).await;
    let mut c = b.client().await;
    let r = c.act(None).await;
    assert_eq!(
        (&r["ok"], &r["err"]),
        (&json!(false), &json!("target_required"))
    );
    assert_eq!(r["id"], "a1");
    // Sticks and session ops go nowhere either, and are counted.
    c.send(input(1, None)).await;
    for op in ["release", "session.take", "hb", "bye"] {
        c.send(json!({"op": op, "src": "mc", "session": 3})).await;
    }
    b.assert_radio_quiet().await;
    assert_eq!(b.unsent(), 5);
}

#[tokio::test]
async fn a_named_frame_goes_to_that_drone_alone() {
    let b = Bench::new(2).await;
    let mut c = b.client().await;
    // The other drone speaking last does not redirect anything.
    b.radio_state(1);
    c.send(action("pause", "a1", Some(2))).await;
    assert_eq!(b.obey().await.0, 2);
    assert_eq!(c.next().await["ok"], true);
    let sent = c.send(input(1, Some(2))).await;
    // The body goes up as the surface sent it.
    assert_eq!(b.datagram().await, (2, sent));
    b.assert_radio_quiet().await;
}

#[tokio::test]
async fn the_only_drone_needs_no_name() {
    let b = Bench::new(1).await;
    let mut c = b.client().await;
    c.send(action("pause", "a1", None)).await;
    assert_eq!(b.obey().await.0, 1);
    assert_eq!(c.next().await["ok"], true);
}

/// A drone at the edge of the range: the station hears nothing, the drone may.
#[tokio::test]
async fn an_action_for_a_drone_nobody_hears_goes_out_and_says_that_nobody_knows() {
    let b = Bench::silent(2, 0).await;
    let mut c = b.client().await;
    for name in ["rth", "land"] {
        let r = c.send(action(name, name, Some(1))).await;
        assert_eq!(b.datagram().await, (1, r));
        // The other drone answers to the same id: that says nothing about this one.
        b.radio_echo(2, json!({"id": name, "ok": true}));
        let r = c.next().await;
        assert_eq!(
            (&r["ok"], &r["err"], &r["id"]),
            (&json!(false), &json!("delivery_unknown"), &json!(name))
        );
    }
    // Its lost-link watch is kept quiet as well, and nobody flies it blind.
    let hb =
        json!({"op": "hb", "src": "mc", "sid": "t1", "session": 3, "target_device": device(1)});
    let hb = c.send(hb).await;
    assert_eq!(b.datagram().await, (1, hb));
    c.send(input(1, Some(1))).await;
    b.assert_radio_quiet().await;
    assert_eq!(b.unsent(), 1);
}

#[tokio::test]
async fn an_action_over_the_radio_is_done_only_when_the_drone_says_so() {
    let b = Bench::new(1).await;
    let mut c = b.client().await;
    c.send(action("arm", "a1", Some(1))).await;
    b.datagram().await;
    c.assert_quiet().await;
    // It has it and waits for its flight controller, for as long as that takes.
    b.radio_echo(1, json!({"id": "a1", "ok": null}));
    b.radio_echo(1, json!({"id": "a0", "ok": true}));
    tokio::time::sleep(Duration::from_millis(2700)).await;
    c.assert_quiet().await;
    b.radio_echo(1, json!({"id": "a1", "ok": false, "err": "not_ready:gps"}));
    let r = c.next().await;
    assert_eq!(
        (&r["ok"], &r["err"], &r["name"]),
        (&json!(false), &json!("not_ready:gps"), &json!("arm"))
    );
    // Without an id nothing can answer it.
    let mut nameless = action("pause", "", Some(1));
    nameless.as_object_mut().unwrap().remove("id");
    c.send(nameless).await;
    assert_eq!(c.next().await["err"], "delivery_unknown");
}

#[tokio::test]
async fn a_drone_too_old_for_addressed_frames_is_sent_nothing_and_its_operator_told() {
    let b = Bench::new(1).await;
    let mut c = b.client().await;
    let mut old = NodeStatus::new(&device(1), 1);
    old.ta = None;
    b.peers.record_status(old);
    assert_eq!(c.act(Some(1)).await["err"], "target_outdated");
    c.send(input(1, Some(1))).await;
    b.assert_radio_quiet().await;
    assert_eq!(b.unsent(), 1);
    // It was updated.
    b.peers.record_status(NodeStatus::new(&device(1), 2));
    c.send(action("rth", "a2", Some(1))).await;
    b.obey().await;
    assert_eq!(c.next().await["ok"], true);
}

/// The app still shows the drone it connected for.
#[tokio::test]
async fn a_connection_without_a_name_never_moves_to_another_drone() {
    let mut b = Bench::new(1).await;
    let (mut c, mut watching) = (b.client().await, b.subscriber(None).await);
    c.send(input(1, None)).await;
    assert_eq!(b.datagram().await.0, 1);
    b.radio_state(1);
    assert_eq!(watching.next().await["from"], 1);
    // A second one joins: the connection goes on with the first.
    b.registry.allocate(&device(2)).unwrap();
    b.relay.roster.set_fleet(&b.registry);
    b.peers.observe_system_id(2, 1);
    c.send(input(2, None)).await;
    assert_eq!(b.datagram().await.0, 1);
    // The first is removed, and the second is the only one.
    b.registry.release(&device(1));
    b.relay.roster.set_fleet(&b.registry);
    assert_eq!(c.act(None).await["err"], "target_required");
    c.send(input(3, None)).await;
    b.radio_state(2);
    watching.assert_quiet().await;
    b.assert_radio_quiet().await;
    // A new connection is for the drone there is now, and a name still works.
    c.send(input(4, Some(2))).await;
    assert_eq!(b.datagram().await.0, 2);
    let mut new = b.client().await;
    new.send(input(1, None)).await;
    assert_eq!(b.datagram().await.0, 2);
}

#[tokio::test]
async fn no_drone_registered_is_a_missing_target() {
    let b = Bench::new(0).await;
    assert_eq!(b.client().await.act(None).await["err"], "target_required");
    assert_eq!(b.client().await.act(Some(1)).await["err"], "target_unknown");
    b.assert_radio_quiet().await;
}

#[tokio::test]
async fn drones_on_one_id_are_flown_by_their_own_operators_on_the_radio() {
    let b = Bench::new(24).await;
    let mut operators = Vec::new();
    for slot in 1..=24 {
        operators.push((slot, b.client().await));
    }
    // Everything passes, not only the way home, whoever else is in the air.
    for name in ["arm", "takeoff", "set_mode"] {
        for (slot, c) in &mut operators {
            c.send(action(name, "a1", Some(*slot))).await;
            let (to, body) = b.obey().await;
            assert_eq!(to, *slot);
            assert_eq!(c.next().await["ok"], true, "{name} {slot}");
            // The drone's pilot checks the name once more.
            let named = pilot::decode_client(&body).unwrap().target_device;
            assert_eq!(named, Some(device(*slot)));
        }
    }
}

#[tokio::test]
async fn a_change_of_ids_or_a_restart_redirects_nothing() {
    let b = Bench::new(2).await;
    let mut c = b.client().await;
    c.send(input(1, Some(1))).await;
    assert_eq!(b.datagram().await.0, 1);
    // Drone 1 moves on and drone 2 takes the id it had; the control service
    // restarts meanwhile.
    b.peers.observe_system_id(1, 8);
    b.peers.observe_system_id(2, 1);
    b.relay.roster.set_members(None);
    c.send(input(2, Some(1))).await;
    assert_eq!(b.datagram().await.0, 1);
    // This station's own relay restarts: nothing heard yet, or only the other one.
    let fresh = Bench::silent(2, 0).await;
    let mut c = fresh.client().await;
    fresh.peers.observe_system_id(2, 1);
    c.send(action("land", "a1", Some(1))).await;
    assert_eq!(fresh.obey().await.0, 1);
    fresh.assert_radio_quiet().await;
}

#[tokio::test]
async fn a_removed_drone_gets_nothing_that_was_meant_for_another() {
    let mut b = Bench::new(2).await;
    let mut c = b.client().await;
    b.registry.release(&device(1));
    b.relay.roster.set_fleet(&b.registry);
    // It still flies and is still heard, on the id drone 2 uses.
    c.send(action("pause", "a1", None)).await;
    assert_eq!(b.obey().await.0, 2);
    assert_eq!(c.next().await["ok"], true);
    assert_eq!(c.act(Some(1)).await["err"], "target_unknown");
    b.assert_radio_quiet().await;
}

#[tokio::test]
async fn a_subscriber_sees_only_the_drone_it_named() {
    let b = Bench::new(2).await;
    let mut two = b.subscriber(Some(2)).await;
    let mut unnamed = b.subscriber(None).await;
    b.radio_state(1);
    b.radio_state(2);
    assert_eq!(two.next().await["from"], 2);
    two.assert_quiet().await;
    unnamed.assert_quiet().await;
    // Subscribing again changes the drone.
    two.subscribe(Some(1)).await;
    tokio::time::sleep(QUIET).await;
    b.radio_state(2);
    b.radio_state(1);
    assert_eq!(two.next().await["from"], 1);
    two.assert_quiet().await;
}

#[tokio::test]
async fn an_unnamed_subscriber_sees_the_only_drone() {
    let b = Bench::silent(1, 0).await;
    let mut c = b.subscriber(None).await;
    b.radio_state(1);
    assert_eq!(c.next().await["from"], 1);
    // A drone on a slot nobody holds is not it.
    b.radio_state(4);
    c.assert_quiet().await;
}

#[tokio::test]
async fn a_slow_subscriber_drops_states_and_counts_them() {
    let b = Bench::new(1).await;
    let (state, rx) = broadcast::channel(16);
    let (out, mut queued) = mpsc::channel(1);
    let (_target, target) = watch::channel(None);
    for _ in 0..3 {
        let _ = state.send(Heard {
            slot: 1,
            link: Link::Radio,
            body: Bytes::from_static(b"s"),
        });
    }
    drop(state);
    forward_states(b.relay.clone(), rx, target, Arc::default(), out).await;
    assert_eq!(queued.recv().await.as_deref(), Some(&b"s"[..]));
    let snap = b.relay.counters.snapshot();
    assert_eq!(snap.pilot_state_subscriber_dropped, 2);
}
