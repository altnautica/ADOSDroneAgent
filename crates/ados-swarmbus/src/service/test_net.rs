//! An in-process radio for the service's own tests: a loopback relay and nodes that
//! run the real loops over it.

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener, UdpSocket};

use super::*;
use crate::radio::loopback::LoopbackConfig;

/// A shared-medium relay: `register` lines on TCP `base`, uplinks on UDP
/// `base + 1`, each delivered to every other node's downlink. The pairs in `deaf`
/// are out of each other's range, in both directions.
pub(super) fn start_relay(deaf: &'static [(&'static str, &'static str)]) -> u16 {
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
                let apart = deaf.iter().any(|(a, b)| {
                    let (a, b) = (a.as_bytes(), b.as_bytes());
                    (a, b) == (src, node.as_bytes()) || (b, a) == (src, node.as_bytes())
                });
                if node.as_bytes() != src && !apart {
                    let _ = out.send_to(&down, addr);
                }
            }
        }
    });
    base
}

pub(super) fn bus(base: u16, node: &str, slot: u8) -> Arc<SwarmBus> {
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

/// One node: receive, transmit unless it is the ground station, the orders loop
/// and the publish loop's prune, all on `clock`.
pub(super) async fn node(
    bus: Arc<SwarmBus>,
    slot: u8,
    dir: &Path,
    clock: &InstantClock,
    cancel: &watch::Receiver<bool>,
) -> (Arc<Mutex<NeighborTable>>, Arc<Wakes>) {
    let table = Arc::new(Mutex::new(NeighborTable::new(slot)));
    let cfg = SwarmBusConfig {
        fleet_id: 1,
        fleet_slot: slot,
        ground_station: slot == ados_link_model::config::SLOT_GROUND,
        socket_dir: dir.join(format!("n{slot}")).to_string_lossy().into_owned(),
        ..SwarmBusConfig::default()
    };
    std::fs::create_dir_all(&cfg.socket_dir).unwrap();
    let (publisher, _) = IpcBroadcast::bind(&cfg.swarm_socket_path(), 8, true, None)
        .await
        .unwrap();
    let state: SharedState = Arc::new(Mutex::new(None));
    let wakes = Arc::new(Wakes::default());
    tokio::spawn(recv_loop(
        bus.clone(),
        table.clone(),
        wakes.clone(),
        clock.clone(),
    ));
    tokio::spawn(orders_loop(
        bus.clone(),
        table.clone(),
        wakes.clone(),
        clock.clone(),
    ));
    if !cfg.is_ground_station() {
        tokio::spawn(transmit_loop(
            bus,
            slot,
            table.clone(),
            state.clone(),
            clock.clone(),
        ));
    }
    tokio::spawn(publish_loop(
        cfg,
        table.clone(),
        state,
        Arc::new(publisher),
        wakes.clone(),
        cancel.clone(),
        clock.clone(),
    ));
    (table, wakes)
}
