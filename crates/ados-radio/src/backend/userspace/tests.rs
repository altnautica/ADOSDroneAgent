//! Hardware-free tests: a fake radio driver daemon on an in-memory stream.

use super::client::RadiodClient;
use super::planes::{LinkKey, RxPlane, TxPlane, UserspacePlanes};
use super::*;
use ados_radio_wire::{
    decode, encode, msg_type, ErrorCode, EventKind, RateKind, RxMsg, TxMsg, RX_FLAG_CRC_OK,
};
use ados_wfb_engine::{generate_keys, OutFrame, RxConfig, RxMeta, TxConfig, WfbRx, WfbTx};
use bytes::Bytes;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

mod reports;

/// A link key whose session epochs stay in memory.
fn unsaved(pair: &ados_wfb_engine::KeyPair) -> LinkKey {
    LinkKey {
        pair: pair.clone(),
        epochs: Default::default(),
    }
}

fn adapter(id: u32, bus: &str, state: AdapterState) -> AdapterInfo {
    AdapterInfo {
        id,
        vid: RTL8812EU_VID,
        pid: RTL8812EU_PID,
        bus_path: bus.into(),
        serial: String::new(),
        rfe: 21,
        state,
    }
}

fn caps() -> Caps {
    Caps {
        tx_5g: true,
        tx_2g: false,
        rx_2g: true,
        widths: 0x1f,
        ldpc: true,
        stbc: true,
        max_nss: 2,
        tx_qdbm_min: 0,
        tx_qdbm_max: 80,
        hop_us_typ: 2500,
    }
}

/// The fake daemon's transmitter.
#[derive(Default)]
pub(super) struct FakeRadio {
    /// Takes frames, sends none: the sent counter stands still.
    dead: AtomicBool,
    /// Leaves counter requests unanswered.
    mute: AtomicBool,
    tx_frames: AtomicU64,
}

/// Fake daemon: answers requests, forwards `Tx` frames to `tx_out`, and
/// pushes every `RxMsg` it gets on `rx_in` to the client.
pub(super) async fn fake_daemon(
    mut s: DuplexStream,
    tx_out: mpsc::Sender<TxMsg>,
    mut rx_in: mpsc::Receiver<RxMsg>,
    radio: Arc<FakeRadio>,
) {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 65536];
    loop {
        tokio::select! {
            n = s.read(&mut chunk) => {
                let Ok(n) = n else { return };
                if n == 0 { return; }
                buf.extend_from_slice(&chunk[..n]);
                while let Ok((m, used)) = decode(&buf) {
                    buf.drain(..used);
                    let reply = match m {
                        Msg::Hello { proto, .. } => Some(Msg::HelloAck { proto, daemon_version: "test-0.1".into() }),
                        Msg::ListAdapters => Some(Msg::AdapterList(vec![
                            adapter(1, "1-1", AdapterState::Open),
                            adapter(2, "1-2", AdapterState::Free),
                        ])),
                        Msg::OpenAdapter { id, .. } => Some(Msg::OpenAck { id, caps: caps() }),
                        Msg::SetTxPower { id, qdbm } => Some(Msg::TxPowerAck { id, applied_qdbm: qdbm.min(60), readback_qdbm: qdbm.min(60) }),
                        Msg::Tx(t) if t.id == 99 => Some(Msg::Error { request_type: msg_type::TX, code: ErrorCode::NoSuchAdapter, message: "no".into() }),
                        Msg::Tx(t) => {
                            if !radio.dead.load(Ordering::Relaxed) {
                                radio.tx_frames.fetch_add(1, Ordering::Relaxed);
                            }
                            let _ = tx_out.send(t).await;
                            None
                        }
                        Msg::GetStats { .. } if radio.mute.load(Ordering::Relaxed) => None,
                        Msg::GetStats { id } => Some(Msg::Stats(StatsMsg {
                            id,
                            tx_frames: radio.tx_frames.load(Ordering::Relaxed),
                            ..StatsMsg::default()
                        })),
                        other => Some(Msg::Ok { request_type: other.type_byte() }),
                    };
                    if let Some(r) = reply {
                        let mut out = Vec::new();
                        encode(&r, &mut out);
                        if s.write_all(&out).await.is_err() { return; }
                    }
                }
            }
            Some(rx) = rx_in.recv() => {
                let mut out = Vec::new();
                encode(&Msg::Rx(rx), &mut out);
                if s.write_all(&out).await.is_err() { return; }
            }
        }
    }
}

struct Rig {
    session: Session,
    tx_frames: mpsc::Receiver<TxMsg>,
    rx_push: mpsc::Sender<RxMsg>,
    radio: Arc<FakeRadio>,
}

async fn rig(want: &str) -> Result<Rig, SessionError> {
    let (a, b) = tokio::io::duplex(1 << 20);
    let (tx_out, tx_frames) = mpsc::channel(4096);
    let (rx_push, rx_in) = mpsc::channel(4096);
    let radio = Arc::<FakeRadio>::default();
    tokio::spawn(fake_daemon(b, tx_out, rx_in, Arc::clone(&radio)));
    let (rd, wr) = tokio::io::split(a);
    let (mut client, pushes) = RadiodClient::over(rd, wr);
    client.hello(CLIENT_NAME).await?;
    assert_eq!(client.daemon_version(), "test-0.1");
    let session = Session::open_on(
        client,
        pushes,
        want,
        &[],
        None,
        ados_radio_wire::FwKind::Normal,
    )
    .await?;
    Ok(Rig {
        session,
        tx_frames,
        rx_push,
        radio,
    })
}

#[test]
fn adapter_selection_by_bus_path_or_first_free() {
    let list = vec![
        adapter(1, "1-1", AdapterState::Open),
        AdapterInfo {
            pid: 0xb812,
            ..adapter(3, "1-3", AdapterState::Free)
        },
        adapter(2, "1-2", AdapterState::Free),
    ];
    assert_eq!(
        pick_adapter(&list, ADAPTER_AUTO, &[]).map(|a| a.id),
        Some(2)
    );
    assert_eq!(pick_adapter(&list, "1-1", &[]).map(|a| a.id), Some(1));
    assert!(
        pick_adapter(&list, "1-3", &[]).is_none(),
        "RTL8812BU is not driven"
    );
    assert!(pick_adapter(&list, "9-9", &[]).is_none());
    // A survey (or idle, or mesh) adapter is passed over by the automatic pick
    // but still opens by name.
    let survey = vec!["1-2".to_string()];
    let more = [list.clone(), vec![adapter(4, "1-4", AdapterState::Free)]].concat();
    assert_eq!(
        pick_adapter(&more, ADAPTER_AUTO, &survey).map(|a| a.id),
        Some(4)
    );
    assert_eq!(
        pick_adapter(&list, ADAPTER_AUTO, &survey).map(|a| a.id),
        None
    );
    assert_eq!(pick_adapter(&list, "1-2", &survey).map(|a| a.id), Some(2));
}

#[tokio::test]
async fn session_opens_the_free_adapter_and_sets_power() {
    let r = rig(ADAPTER_AUTO).await.unwrap();
    assert_eq!(r.session.adapter.id, 2);
    assert!(r.session.caps.tx_5g);
    assert_eq!(r.session.set_tx_power(80).await.unwrap(), (60, 60));
    r.session.set_channel(149, 20, true).await.unwrap();
    assert!(matches!(rig("7-7").await, Err(SessionError::NoAdapter(_))));
}

fn rate() -> RateSel {
    RateSel {
        mcs: 1,
        width_mhz: 20,
        sgi: false,
        ldpc: true,
        stbc: false,
        vht: false,
    }
}

#[tokio::test]
async fn udp_payload_goes_out_as_engine_frames_the_ground_decodes() {
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    let keys = generate_keys().unwrap();
    let rx = r.session.take_rx().unwrap();
    let tx_planes = [TxPlane {
        name: "data",
        radio_port: 0,
        link_id: 0x0102,
        udp_in: 0,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        mcs: 1,
    }];
    let planes = UserspacePlanes::start(
        Arc::clone(&r.session.client),
        rx,
        2,
        &unsaved(&keys.drone),
        rate(),
        &tx_planes,
        &[],
    )
    .await
    .unwrap();
    let src = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let payload = b"video bytes".to_vec();
    src.send_to(&payload, planes.tx_addr(0).unwrap())
        .await
        .unwrap();

    let mut ground = WfbRx::new(
        RxConfig {
            link_id: 0x0102,
            radio_port: 0,
            epoch_floor: 0,
        },
        &keys.gs,
    );
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while got.is_empty() && Instant::now() < deadline {
        let t = tokio::time::timeout(Duration::from_secs(1), r.tx_frames.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.id, 2);
        assert_eq!(t.rate_kind, RateKind::Ht);
        assert_eq!(t.rate, 1);
        assert_ne!(t.flags & ados_radio_wire::TX_FLAG_LDPC, 0);
        ground.on_frame(&t.mpdu, &RxMeta::default(), &mut got);
    }
    assert_eq!(got, vec![payload]);
    let (datagrams, bytes_in, _, accepted) = planes.tx_counts(0).unwrap();
    assert_eq!((datagrams, bytes_in), (1, payload_len()));
    assert!(accepted > bytes_in, "frames carry headers and FEC parity");
    // The per-second report feeds the transmit watchdogs' counters. Session
    // re-announces keep adding frames, so the reported total sits between the
    // count read above and the count now.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let t = planes.watchdog_stats(0).unwrap().totals();
    assert!(t.lines >= 1);
    assert_eq!(t.bytes_in, payload_len());
    let accepted_now = planes.tx_counts(0).unwrap().3;
    assert!((accepted..=accepted_now).contains(&t.bytes_injected));
}

fn payload_len() -> u64 {
    b"video bytes".len() as u64
}

#[tokio::test]
async fn aux_planes_open_and_close_at_runtime() {
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    let keys = generate_keys().unwrap();
    let rx = r.session.take_rx().unwrap();
    let planes = UserspacePlanes::start(
        Arc::clone(&r.session.client),
        rx,
        2,
        &unsaved(&keys.drone),
        rate(),
        &[],
        &[],
    )
    .await
    .unwrap();
    assert!(!planes.has_plane(2));
    planes
        .add_tx(TxPlane {
            name: "aux",
            radio_port: 2,
            link_id: 0x0102,
            udp_in: 0,
            fec_k: 1,
            fec_n: 2,
            fec_timeout_ms: 0,
            mcs: 1,
        })
        .await
        .unwrap();
    planes
        .add_rx(RxPlane {
            name: "aux",
            radio_port: 3,
            link_id: 0x0100,
            udp_out: 9,
        })
        .await
        .unwrap();
    assert!(planes.has_plane(2) && planes.has_plane(3));
    assert!(planes.remove(2));
    assert!(planes.remove(3));
    assert!(!planes.has_plane(2) && !planes.has_plane(3));
    assert!(!planes.remove(2));
}

#[tokio::test]
async fn received_frames_come_out_on_the_receive_plane_port() {
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    let keys = generate_keys().unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let out_port = sink.local_addr().unwrap().port();
    let rx = r.session.take_rx().unwrap();
    let rx_planes = [RxPlane {
        name: "control",
        radio_port: 1,
        link_id: 0x0100,
        udp_out: out_port,
    }];
    let key = unsaved(&keys.drone);
    let planes = UserspacePlanes::start(
        Arc::clone(&r.session.client),
        rx,
        2,
        &key,
        rate(),
        &[],
        &rx_planes,
    )
    .await
    .unwrap();

    // The ground transmits on the uplink control plane.
    let cfg = TxConfig {
        link_id: 0x0100,
        radio_port: 1,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        frame_type: ados_wfb_engine::FrameType::Data,
        rate: rate(),
        epoch: 77,
    };
    let mut gtx = WfbTx::new(cfg, &keys.gs).unwrap();
    let mut frames: Vec<OutFrame> = Vec::new();
    gtx.push(b"hop ack", &mut frames);
    for f in frames {
        r.rx_push
            .send(RxMsg {
                id: 2,
                tsf_us: 1,
                channel: 149,
                width_mhz: 20,
                rate_kind: RateKind::Ht,
                rate: 1,
                nss: 1,
                flags: RX_FLAG_CRC_OK,
                rssi_dbm: vec![-40, -45],
                snr_db: vec![30, 28],
                mpdu: Bytes::from(f.mpdu),
            })
            .await
            .unwrap();
    }
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), sink.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n], b"hop ack");
    assert!(planes.last_valid_rx().is_some());
    assert_eq!(planes.rx_stats(1).unwrap().packets_outgoing, 1);

    // The next per-second interval carries the decode and the signal of the
    // strongest chain, at the PHY the frames arrived on.
    let links = planes.rx_links();
    let block = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Some((_, b)) = links.latest(1).filter(|(_, b)| b.packets_received > 0) {
                return b;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!((block.rssi_dbm, block.rssi_min), (-40.0, -45.0));
    assert_eq!((block.mcs_index, block.bandwidth_mhz), (Some(1), Some(20)));
    assert!(links.latest(3).is_none() && !links.has_plane(3));
    assert_eq!(key.epochs.plane(0x0100, 1).floor(), 77);
}

#[tokio::test]
async fn refused_transmit_frames_are_counted_not_mistaken_for_replies() {
    let r = rig(ADAPTER_AUTO).await.unwrap();
    let c = &r.session.client;
    c.send_tx(TxMsg {
        id: 99,
        flags: 0,
        rate_kind: RateKind::Ht,
        rate: 0,
        nss: 1,
        width_mhz: 20,
        power_offset_qdb: 0,
        channel: 0,
        mpdu: Bytes::from_static(&[0x08, 0, 0, 0]),
    });
    // The next request still gets its own answer.
    assert_eq!(r.session.set_tx_power(20).await.unwrap(), (20, 20));
    assert_eq!(c.tx_counts().2, 1);
}

#[tokio::test]
async fn plane_control_drives_the_userspace_planes() {
    use crate::process::PlaneControl;
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    let keys = generate_keys().unwrap();
    let rx = r.session.take_rx().unwrap();
    let cfg = WfbConfig {
        aux_tx_port: 0,
        aux_rx_port: 9,
        ..WfbConfig::default()
    };
    let data = TxPlane {
        name: "data",
        radio_port: 0,
        link_id: 0x0102,
        udp_in: 0,
        fec_k: cfg.fec_k,
        fec_n: cfg.fec_n,
        fec_timeout_ms: 0,
        mcs: cfg.mcs_index,
    };
    let planes = UserspacePlanes::start(
        Arc::clone(&r.session.client),
        rx,
        2,
        &unsaved(&keys.drone),
        rate(),
        &[data],
        &[],
    )
    .await
    .unwrap();
    let mut ctl = control::UserspaceControl::new(Arc::new(r.session), planes, cfg.clone());

    assert!(ctl.set_manual_tier(3, 4, 6).await);
    assert_eq!((ctl.data_fec(), ctl.data_mcs()), ((4, 6), 3));
    assert!(!ctl.set_fec(6, 4).await, "k above n is refused");
    assert!(!ctl.set_mcs(200).await);
    assert_eq!(ctl.apply_counters().tx_cmd, 2);
    // The fake daemon caps power at 60 qdBm (15 dBm).
    assert_eq!(ctl.apply_tx_power(20, 30, false).await, Some(15));

    assert!(!ctl.aux_active());
    assert!(ctl.open_aux_stream(&cfg).await);
    assert!(ctl.aux_active() && ctl.aux_wanted());
    ctl.close_aux_stream().await;
    assert!(!ctl.aux_active() && !ctl.aux_wanted());
    assert_eq!(ctl.data_tx_pid(), None);
    assert_eq!(ctl.exited_plane(), None);

    // A thermal re-lock is logged only; an unplug loses the adapter and ends
    // the planes once, so the service respawns the group.
    let ev = |kind| client::AdapterEvent {
        id: 2,
        kind,
        detail: 0,
    };
    assert!(!ctl.session().note_event(&ev(EventKind::ThermalRelock)));
    assert_eq!(ctl.exited_plane(), None);
    assert!(ctl.session().note_event(&ev(EventKind::Unplugged)));
    assert_eq!(ctl.exited_plane(), Some("radio_adapter"));
    assert_eq!(ctl.exited_plane(), None);
}
