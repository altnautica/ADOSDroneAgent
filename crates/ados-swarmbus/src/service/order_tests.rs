use super::command::handle;
use super::test_net::{bus, node, start_relay};
use super::*;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const WAIT: Duration = Duration::from_secs(20);

fn bound(slot: u8) -> Mutex<NeighborTable> {
    let table = Mutex::new(NeighborTable::new(slot));
    table.lock().set_fleet_key_bound(true);
    table
}

fn directive(slots: &[u8]) -> String {
    json!({
        "cmd": "directive",
        "floor": 1_000,
        "directive": {"mode": "hold", "slots": slots, "ttl_s": 60},
    })
    .to_string()
}

/// Poll `done` until it holds.
async fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn a_command_changes_the_orders_or_says_why_not() {
    let now = Instant::now();
    let table = bound(0);
    let run = |line: &str| handle(&table, line, now);

    let (reply, changed) = run(&directive(&[1, 2]));
    assert!(changed);
    assert_eq!(reply, json!({"ok": true, "epoch": 1_000, "on_air": false}));
    let (reply, _) = run(r#"{"cmd":"stop","floor":900}"#);
    assert_eq!(reply["epoch"], json!(1_001), "above everything held");
    assert!(table.lock().orders().stopped());

    let refusals = [
        (directive(&[1]), "swarm_stop_latched"),
        (directive(&[]), "invalid_directive"),
        (r#"{"cmd":"land"}"#.to_string(), "invalid_directive"),
        ("not json".to_string(), "invalid_directive"),
    ];
    for (line, code) in refusals {
        let (reply, changed) = run(&line);
        assert_eq!(
            (&reply["ok"], &reply["error"]),
            (&json!(false), &json!(code))
        );
        assert!(!changed);
    }
    assert_eq!(
        table.lock().orders().epoch(),
        1_001,
        "a refusal changes nothing"
    );

    let (reply, _) = run(r#"{"cmd":"resume"}"#);
    assert_eq!(reply["epoch"], json!(1_002));
    assert!(!table.lock().orders().stopped());
}

/// Without a fleet key nobody would trust a directive, and an operator can still
/// stop the aircraft in front of them.
#[test]
fn an_unbound_node_refuses_a_directive_and_still_stops_itself() {
    let table = Mutex::new(NeighborTable::new(3));
    let (reply, _) = handle(&table, &directive(&[3]), Instant::now());
    assert_eq!(reply["error"], json!("fleet_key_unbound"));
    let (reply, changed) = handle(&table, r#"{"cmd":"stop"}"#, Instant::now());
    assert_eq!(
        (&reply["ok"], &reply["on_air"]),
        (&json!(true), &json!(false))
    );
    assert!(changed && table.lock().orders().stopped());
}

#[tokio::test]
async fn the_command_socket_answers_and_wakes_the_loops() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("swarm-cmd.sock");
    let table = Arc::new(bound(0));
    let wakes = Arc::new(Wakes::default());
    let server = tokio::spawn(command_loop(
        path.clone(),
        table.clone(),
        wakes.clone(),
        InstantClock::wall(),
    ));
    until("the socket is bound", || path.exists()).await;
    let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
    stream
        .write_all(b"{\"cmd\":\"stop\",\"floor\":7}\n")
        .await
        .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply, json!({"ok": true, "epoch": 7, "on_air": false}));
    assert!(table.lock().orders().stopped());
    for wake in [&wakes.ordered, &wakes.changed] {
        tokio::time::timeout(WAIT, wake.notified())
            .await
            .expect("woken");
    }
    server.abort();
}

/// The ground station stops the fleet. Slot 2 is out of its range and is told by
/// slot 1; the station sees slot 1 confirm, and never claims it for a slot it does
/// not hear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_reaches_a_drone_the_ground_station_cannot_hear() {
    let dir = tempfile::tempdir().unwrap();
    let (cancel, cancel_rx) = watch::channel(false);
    let clock = InstantClock::wall();
    let base = start_relay(&[("gs-swarm", "b-swarm")]);
    let (gs, wakes) = node(bus(base, "gs-swarm", 0), 0, dir.path(), &clock, &cancel_rx).await;
    let (a, _) = node(bus(base, "a-swarm", 1), 1, dir.path(), &clock, &cancel_rx).await;
    let (b, _) = node(bus(base, "b-swarm", 2), 2, dir.path(), &clock, &cancel_rx).await;
    for table in [&gs, &a, &b] {
        table.lock().set_fleet_key_bound(true);
    }
    until("a hears b", || a.lock().get(2).is_some()).await;

    let (reply, _) = handle(&gs, r#"{"cmd":"stop","floor":50}"#, clock.now());
    wakes.ordered.notify_one();
    assert_eq!(reply["epoch"], json!(50));
    until("b is stopped", || b.lock().orders().stopped()).await;
    assert_eq!(b.lock().orders().latch_epoch(), 50);
    let confirmed = |table: &Mutex<NeighborTable>, slot: u8| {
        let t = table.lock();
        let row = t.get(slot).map(|n| (n.beacon.stop_latched, n.beacon.epoch));
        row == Some((true, 50))
    };
    until("the station sees a confirm", || confirmed(&gs, 1)).await;
    until("a sees b confirm", || confirmed(&a, 2)).await;
    assert!(gs.lock().get(2).is_none(), "never heard, never confirmed");
    let _ = cancel.send(true);
}

/// A neighbour's new position reaches the control loop when it lands, not at the
/// next beacon period.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_beacon_is_published_on_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let (_cancel, cancel_rx) = watch::channel(false);
    let cfg = SwarmBusConfig {
        fleet_slot: 1,
        socket_dir: dir.path().to_string_lossy().into_owned(),
        ..SwarmBusConfig::default()
    };
    let sock = cfg.swarm_socket_path();
    let (publisher, _) = IpcBroadcast::bind(&sock, 8, true, None).await.unwrap();
    let table = Arc::new(bound(1));
    let wakes = Arc::new(Wakes::default());
    // This clock stops short of a second beacon period, so only the wake-up can
    // have the table published again.
    let feed = ados_time::SimFeed::new();
    let clock = InstantClock::new(ados_time::Clock::Sim(feed.clone()));
    let tick = |seq: u32, sim_ns: u64| {
        let tick = ados_time::wire::Tick {
            flags: 0,
            seq,
            sim_ns,
            grant_ns: sim_ns,
            speed: 1.0,
        };
        feed.ingest(&tick, Instant::now());
    };
    tick(1, 0);
    tokio::spawn(publish_loop(
        cfg,
        table.clone(),
        Arc::new(Mutex::new(None)),
        Arc::new(publisher),
        wakes.clone(),
        cancel_rx,
        clock,
    ));
    let stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
    let mut lines = BufReader::new(stream).lines();
    let first = tokio::time::timeout(WAIT, lines.next_line()).await;
    assert!(first
        .unwrap()
        .unwrap()
        .unwrap()
        .contains(r#""neighbors":[]"#));

    let beacon = crate::beacon::SwarmBeacon {
        slot: 2,
        ..Default::default()
    };
    table.lock().record_next(beacon, None, Instant::now());
    wakes.changed.notify_one();
    let landed = async {
        let mut seq = 1;
        loop {
            seq += 1;
            // Never as far as the next beacon period.
            tick(seq, u64::from(seq.min(45)) * 10_000_000);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let published = async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.contains(r#""slot":2"#) {
                return;
            }
        }
        panic!("the publisher went away");
    };
    tokio::select! {
        done = tokio::time::timeout(WAIT, published) => done.expect("published on receipt"),
        () = landed => unreachable!(),
    }
}
