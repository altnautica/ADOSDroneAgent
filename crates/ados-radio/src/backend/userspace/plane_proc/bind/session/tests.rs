use std::io::Read;

use ados_wfb_engine::{FrameType, OutFrame, RxConfig, RxMeta, Tunnel, TxConfig, TUN_MTU};
use base64::Engine;
use smoltcp::iface::SocketSet;
use smoltcp::socket::tcp;

use super::super::{bundle, link_id, radio::bind_key, rate, DRONE, GROUND};
use super::*;

/// The engine tunnel of one bind side, under the shared bind key.
fn tunnel(p: super::super::BindProfile) -> Tunnel {
    let tx = TxConfig {
        link_id: link_id(),
        radio_port: p.tx_port,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        frame_type: FrameType::Data,
        rate: rate(),
        epoch: 0,
    };
    let rx = RxConfig {
        link_id: link_id(),
        radio_port: p.rx_port,
        epoch_floor: 0,
    };
    Tunnel::new(tx, rx, &bind_key().unwrap()).unwrap()
}

const META: RxMeta = RxMeta {
    rssi_dbm: [-40, -42],
    snr_db: [30, 30],
    adapter: 0,
    tsf_us: 0,
};

/// Carry every packet `from` queued across a tunnel pair into `to`.
fn carry(
    from: &mut VecDeque<Vec<u8>>,
    tx: &mut Tunnel,
    rx: &mut Tunnel,
    to: &mut VecDeque<Vec<u8>>,
) {
    let now = Instant::now();
    let mut frames: Vec<OutFrame> = Vec::new();
    while let Some(p) = from.pop_front() {
        tx.send(now, &p, &mut frames);
    }
    tx.tick(now, &mut frames);
    let mut packets = Vec::new();
    for f in frames {
        rx.on_frame(&f.mpdu, &META, &mut packets);
    }
    to.extend(packets);
}

/// Run a ground session against a drone bind server that answers `BIND`
/// with `bind_reply`, and return the outcome and the bundle it received.
fn bind_against(bind_reply: &str) -> (Option<Outcome>, Option<String>) {
    let start = Instant::now();
    let key: Vec<u8> = (0..64).collect();
    let mut ground = Session::new(
        bundle::encode(&key, 1),
        TUN_MTU,
        start,
        start + Duration::from_secs(20),
    );
    let mut drone_dev = Queues {
        mtu: TUN_MTU,
        ..Queues::default()
    };
    let mut drone_iface = interface(&mut drone_dev, DRONE_IP);
    let mut drone_sockets = SocketSet::new(Vec::new());
    let server = drone_sockets.add(tcp_socket());
    drone_sockets
        .get_mut::<tcp::Socket>(server)
        .listen(BIND_TCP_PORT)
        .unwrap();
    let (mut g_tun, mut d_tun) = (tunnel(GROUND), tunnel(DRONE));
    let mut lines = Lines::default();
    let mut received = None;

    // Paced like the service loop, so the stack's timers (delayed ACK) run.
    for _ in 0..5_000 {
        std::thread::sleep(Duration::from_millis(1));
        if let Some(outcome) = ground.step(Instant::now()) {
            return (outcome, received);
        }
        carry(
            &mut ground.dev.tx,
            &mut g_tun,
            &mut d_tun,
            &mut drone_dev.rx,
        );
        drone_iface.poll(
            smoltcp::time::Instant::now(),
            &mut drone_dev,
            &mut drone_sockets,
        );
        let s = drone_sockets.get_mut::<tcp::Socket>(server);
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        while s.can_recv() {
            let n = s.recv_slice(&mut buf).unwrap();
            lines.push(&buf[..n], &mut got);
        }
        for l in got {
            if l == "VERSION" {
                s.send_slice(b"OK\tdrone-test\r\n").unwrap();
            } else if let Some(b) = l.strip_prefix("BIND\t") {
                received = Some(b.to_owned());
                s.send_slice(format!("{bind_reply}\r\n").as_bytes())
                    .unwrap();
            }
        }
        if s.state() == tcp::State::CloseWait {
            s.close();
        }
        drone_iface.poll(
            smoltcp::time::Instant::now(),
            &mut drone_dev,
            &mut drone_sockets,
        );
        carry(
            &mut drone_dev.tx,
            &mut d_tun,
            &mut g_tun,
            &mut ground.dev.rx,
        );
    }
    panic!(
        "the session never finished: ground {:?}, tunnels g {:?} d {:?}",
        ground.debug_state(),
        g_tun.rx_stats(),
        d_tun.rx_stats()
    );
}

#[test]
fn a_ground_session_hands_the_drone_its_key_over_the_bind_tunnel() {
    let (outcome, received) = bind_against("OK");
    assert_eq!(outcome, Some(Outcome::Accepted("drone-test".into())));
    let gz = base64::engine::general_purpose::STANDARD
        .decode(received.unwrap())
        .unwrap();
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(&gz[..])
        .read_to_end(&mut tar)
        .unwrap();
    let key: Vec<u8> = (0..64).collect();
    assert_eq!(&tar[512..576], &key[..], "drone.key arrives intact");
}

#[test]
fn a_drone_refusal_is_reported_with_its_reason() {
    let (outcome, _) = bind_against("ERR\tkey rejected");
    assert_eq!(outcome, Some(Outcome::Refused("key rejected".into())));
}

#[test]
fn no_listener_ends_at_the_deadline_without_an_outcome() {
    let start = Instant::now();
    let mut ground = Session::new("x".into(), TUN_MTU, start, start);
    assert_eq!(ground.step(start + Duration::from_millis(1)), Some(None));
}
