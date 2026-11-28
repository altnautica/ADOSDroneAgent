//! The bus on the simulator's clock: at 4× two peers beacon at 2 Hz of sim
//! time and stay in each other's table for a whole sim minute.

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener, UdpSocket};

use ados_time::{wire::Tick, Clock, SimFeed};

use super::*;
use crate::radio::loopback::LoopbackConfig;

const SPEED: u64 = 4;
const SIM_RUN: Duration = Duration::from_secs(60);

/// A shared-medium relay with no impairment: `register` lines on TCP `base`,
/// uplinks on UDP `base + 1`, each delivered to every other node's downlink.
fn start_relay() -> u16 {
    let (control, data) = loop {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = control.local_addr().unwrap().port();
        if port == u16::MAX {
            continue;
        }
        if let Ok(data) = UdpSocket::bind(("127.0.0.1", port + 1)) {
            break (control, data);
        }
    };
    let base = control.local_addr().unwrap().port();
    let downlinks: Arc<Mutex<Vec<(String, SocketAddr)>>> = Arc::default();
    let regs = downlinks.clone();
    std::thread::spawn(move || {
        for conn in control.incoming().flatten() {
            let ip = conn.peer_addr().unwrap().ip();
            let mut line = String::new();
            if BufReader::new(conn).read_line(&mut line).is_err() {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            if req["direction"] == "rx" {
                let port = req["port"].as_u64().unwrap() as u16;
                let node = req["node"].as_str().unwrap().to_string();
                regs.lock().push((node, SocketAddr::new(ip, port)));
            }
        }
    });
    std::thread::spawn(move || {
        let out = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut buf = [0u8; 65536];
        while let Ok((n, _)) = data.recv_from(&mut buf) {
            let dg = &buf[..n];
            let name_len = dg[4] as usize;
            let src = &dg[5..5 + name_len];
            let mut down = dg[..4].to_vec();
            down.extend_from_slice(&dg[5 + name_len..]);
            for (node, addr) in downlinks.lock().iter() {
                if node.as_bytes() != src {
                    let _ = out.send_to(&down, addr);
                }
            }
        }
    });
    base
}

fn bus(base: u16, node: &str, slot: u8) -> Arc<SwarmBus> {
    let transport = Transport::Loopback(LoopbackConfig {
        relay_host: "127.0.0.1".into(),
        relay_port: base,
        node: node.into(),
        node_addr: None,
        listen: "127.0.0.1:0".parse().unwrap(),
    });
    let cipher = Arc::new(SwarmCipher::new(&[7; 32]));
    Arc::new(SwarmBus::open_on(&transport, "unused", 1, slot, cipher).unwrap())
}

/// One node: receive, transmit and the publish loop's prune, all on `clock`.
async fn node(
    bus: Arc<SwarmBus>,
    slot: u8,
    dir: &Path,
    clock: &InstantClock,
    cancel: &watch::Receiver<bool>,
) -> Arc<Mutex<NeighborTable>> {
    let table = Arc::new(Mutex::new(NeighborTable::new(slot)));
    let cfg = SwarmBusConfig {
        fleet_id: 1,
        fleet_slot: slot,
        socket_dir: dir.join(format!("n{slot}")).to_string_lossy().into_owned(),
        ..SwarmBusConfig::default()
    };
    std::fs::create_dir_all(&cfg.socket_dir).unwrap();
    let (publisher, _) = IpcBroadcast::bind(&cfg.swarm_socket_path(), 8, true, None)
        .await
        .unwrap();
    let state: SharedState = Arc::new(Mutex::new(None));
    tokio::spawn(recv_loop(bus.clone(), table.clone(), clock.clone()));
    tokio::spawn(transmit_loop(
        bus,
        slot,
        table.clone(),
        state,
        clock.clone(),
    ));
    tokio::spawn(publish_loop(
        cfg,
        table.clone(),
        Arc::new(publisher),
        cancel.clone(),
        clock.clone(),
    ));
    table
}

/// With the beacon timer on wall time a 4× run beacons a quarter as often
/// per sim second (about 27 a sim minute instead of about 109), and the
/// neighbour table, aged on sim time, sees each peer only every 2.2 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_peers_stay_neighbours_for_a_sim_minute_at_4x() {
    let feed = SimFeed::new();
    let clock = InstantClock::new(Clock::Sim(feed.clone()));
    let driver = tokio::spawn(async move {
        let start = std::time::Instant::now();
        let mut seq = 0u32;
        loop {
            seq += 1;
            let sim_ns = start.elapsed().as_nanos() as u64 * SPEED;
            let tick = Tick {
                flags: 0,
                seq,
                sim_ns,
                grant_ns: sim_ns,
                speed: SPEED as f64,
            };
            feed.ingest(&tick, std::time::Instant::now());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (cancel, cancel_rx) = watch::channel(false);
    let base = start_relay();
    let a = node(bus(base, "a-swarm", 1), 1, dir.path(), &clock, &cancel_rx).await;
    let b = node(bus(base, "b-swarm", 2), 2, dir.path(), &clock, &cancel_rx).await;

    let t0 = clock.now();
    let mut check = clock.clock().interval(Duration::from_millis(250));
    let wall_deadline = std::time::Instant::now() + Duration::from_secs(45);
    loop {
        check.tick().await;
        let now = clock.now();
        let sim = now.saturating_duration_since(t0);
        if sim >= SIM_RUN {
            break;
        }
        assert!(
            std::time::Instant::now() < wall_deadline,
            "the sim clock stalled"
        );
        // The first beacons need a period plus jitter to land.
        if sim < Duration::from_secs(2) {
            continue;
        }
        for (table, peer) in [(&a, 2u8), (&b, 1u8)] {
            let t = table.lock();
            let n = t.get(peer);
            assert!(n.is_some(), "slot {peer} dropped at sim {sim:?}");
            assert!(
                !n.unwrap().is_stale(now),
                "slot {peer} stale at sim {sim:?}"
            );
        }
    }
    for (table, peer) in [(&a, 2u8), (&b, 1u8)] {
        let c = table.lock().counters();
        assert!(
            c.beacons_rx >= 90,
            "{} beacons from slot {peer} in a sim minute: the beacon timer is not on sim time",
            c.beacons_rx
        );
        assert_eq!(c.beacons_stale_dropped, 0);
    }
    let _ = cancel.send(true);
    driver.abort();
}
