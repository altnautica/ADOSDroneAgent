//! Plane processes against the fake radio driver daemon.

use super::*;
use crate::backend::userspace::tests::fake_daemon;
use ados_radio_wire::{RxMsg, TxMsg};
use ados_wfb_engine::{generate_keys, KeyPair};
use bytes::Bytes;
use std::sync::Arc;
use tokio::sync::mpsc;

struct Daemon {
    client: RadiodClient,
    pushes: Pushes,
    tx_frames: mpsc::Receiver<TxMsg>,
    rx_push: mpsc::Sender<RxMsg>,
}

async fn daemon() -> Daemon {
    let (a, b) = tokio::io::duplex(1 << 20);
    let (tx_out, tx_frames) = mpsc::channel(256);
    let (rx_push, rx_in) = mpsc::channel(256);
    tokio::spawn(fake_daemon(b, tx_out, rx_in, Arc::default()));
    let (rd, wr) = tokio::io::split(a);
    let (mut client, pushes) = RadiodClient::over(rd, wr);
    client.hello("plane-test").await.unwrap();
    Daemon {
        client,
        pushes,
        tx_frames,
        rx_push,
    }
}

fn key_file(dir: &std::path::Path, name: &str, kp: &KeyPair) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, kp.to_bytes()).unwrap();
    path
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn engine_frames(kp: &KeyPair, link_id: u32, radio_port: u8, payload: &[u8]) -> Vec<OutFrame> {
    let rate = RateSel {
        mcs: 1,
        width_mhz: 20,
        sgi: false,
        ldpc: false,
        stbc: false,
        vht: false,
    };
    let cfg = TxConfig {
        link_id,
        radio_port,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        frame_type: FrameType::Data,
        rate,
        epoch: 0,
    };
    let mut tx = WfbTx::new(cfg, kp).unwrap();
    let mut frames = Vec::new();
    tx.push(payload, &mut frames);
    frames
}

#[test]
fn the_receive_filter_selects_exactly_its_channel() {
    let keys = generate_keys().unwrap();
    let frame = &engine_frames(&keys.drone, 0x0102, 2, b"x")[0].mpdu;
    let matches = |cid| {
        let (mask, value) = channel_filter(cid);
        (0..RX_MATCH_LEN).all(|i| frame[i] & mask[i] == value[i])
    };
    assert!(matches(channel_id(0x0102, 2)));
    assert!(!matches(channel_id(0x0102, 3)));
    assert!(!matches(channel_id(0x0103, 2)));
}

#[tokio::test]
async fn a_receive_plane_decodes_its_adapter_frames_onto_udp() {
    let dir = tempfile::tempdir().unwrap();
    let keys = generate_keys().unwrap();
    let d = daemon().await;
    let sink = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let args = RxArgs {
        radio_port: 2,
        link_id: 0x0102,
        host: "127.0.0.1".into(),
        udp_out: sink.local_addr().unwrap().port(),
        key: key_file(dir.path(), "gs.key", &keys.gs),
        epoch_floor: 0,
        log_ms: 1000,
        adapters: vec!["1-1".into()],
    };
    let plane = tokio::spawn(run_rx_on(d.client, d.pushes, args));
    // Frames from an adapter the plane did not open are ignored.
    for (id, payload) in [(2u32, &b"other adapter"[..]), (1, &b"aux status"[..])] {
        for f in engine_frames(&keys.drone, 0x0102, 2, payload) {
            d.rx_push
                .send(RxMsg {
                    id,
                    tsf_us: 0,
                    channel: 149,
                    width_mhz: 20,
                    rate_kind: RateKind::Ht,
                    rate: 1,
                    nss: 1,
                    flags: RX_FLAG_CRC_OK,
                    rssi_dbm: vec![-50, -55],
                    snr_db: vec![30, 25],
                    mpdu: Bytes::from(f.mpdu),
                })
                .await
                .unwrap();
        }
    }
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), sink.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n], b"aux status");
    plane.abort();
}

#[tokio::test]
async fn a_transmit_plane_turns_udp_into_frames_on_its_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let keys = generate_keys().unwrap();
    let mut d = daemon().await;
    let port = free_udp_port();
    let args = TxArgs {
        radio_port: 3,
        link_id: 0x0100,
        udp_in: port,
        key: key_file(dir.path(), "gs.key", &keys.gs),
        epoch: 0,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        bandwidth_mhz: 20,
        mcs: 2,
        stbc: false,
        ldpc: true,
        short_gi: false,
        log_ms: 1000,
        adapter: "1-1".into(),
    };
    let plane = tokio::spawn(run_tx_on(d.client, d.pushes, args));
    let src = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut drone = WfbRx::new(
        RxConfig {
            link_id: 0x0100,
            radio_port: 3,
            epoch_floor: 0,
        },
        &keys.drone,
    );
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while got.is_empty() && Instant::now() < deadline {
        // Resend until the plane has bound its port.
        let _ = src.send_to(b"gcs command", ("127.0.0.1", port)).await;
        if let Ok(Some(t)) =
            tokio::time::timeout(Duration::from_millis(200), d.tx_frames.recv()).await
        {
            assert_eq!((t.id, t.rate, t.width_mhz), (1, 2, 20));
            drone.on_frame(&t.mpdu, &RxMeta::default(), &mut got);
        }
    }
    assert_eq!(got.first().map(Vec::as_slice), Some(&b"gcs command"[..]));
    plane.abort();
}

#[test]
fn link_power_stays_inside_the_power_budget() {
    let cfg = |dbm: i8, max: i8| ados_link_model::config::WfbConfig {
        tx_power_dbm: dbm,
        tx_power_max_dbm: max,
        ..ados_link_model::config::WfbConfig::default()
    };
    assert_eq!(super::budget_qdbm(&cfg(10, 15)), 40);
    assert_eq!(super::budget_qdbm(&cfg(30, 15)), 60, "held at the ceiling");
    assert_eq!(super::budget_qdbm(&cfg(0, 15)), 4, "held at the floor");
    assert_eq!(
        super::budget_qdbm(&cfg(10, 0)),
        4,
        "a zero ceiling is the floor"
    );
}
