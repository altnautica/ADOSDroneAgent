//! What the planes claim about the radio: injected bytes, a lost adapter, and
//! which frames follow the adaptive rate or go ahead of the video.

use super::*;
use crate::backend::userspace::plane_proc::mesh::MESH_PORT;
use crate::backend::userspace::planes::tx_msg;
use crate::process::PlaneControl;
use ados_link_model::hop::caps::LinkPhy;
use ados_radio_wire::TX_FLAG_PRIORITY;
use ados_wfb_engine::frame::channel_id_of;

fn tx_plane(name: &'static str, radio_port: u8) -> TxPlane {
    TxPlane {
        name,
        radio_port,
        link_id: 0x0102,
        udp_in: 0,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        mcs: 1,
    }
}

/// The data and control planes on the free adapter.
async fn drone(r: &mut Rig) -> UserspacePlanes {
    UserspacePlanes::start(
        Arc::clone(&r.session.client),
        r.session.take_rx().unwrap(),
        r.session.adapter.id,
        &unsaved(&generate_keys().unwrap().drone),
        rate(),
        &[tx_plane("data", 0), tx_plane("control", 1)],
        &[],
    )
    .await
    .unwrap()
}

async fn offer(planes: &UserspacePlanes, radio_port: u8) {
    let src = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    src.send_to(b"payload", planes.tx_addr(radio_port).unwrap())
        .await
        .unwrap();
}

/// Wait until `done`, at most 5 s.
async fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_dead_transmitter_reports_no_injected_bytes() {
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    r.radio.dead.store(true, Ordering::Relaxed);
    let planes = drone(&mut r).await;
    let totals = || planes.watchdog_stats(0).unwrap().totals();

    offer(&planes, 0).await;
    until("the offered bytes are reported", || totals().bytes_in > 0).await;
    assert!(planes.tx_counts(0).unwrap().3 > 0, "the daemon took frames");
    assert_eq!(totals().bytes_injected, 0);

    r.radio.dead.store(false, Ordering::Relaxed);
    offer(&planes, 0).await;
    until("a live transmitter injects", || totals().bytes_injected > 0).await;
}

#[tokio::test]
async fn a_daemon_that_stops_answering_stops_the_reports() {
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    let planes = drone(&mut r).await;
    until("a first report", || planes.reports() > 0).await;

    r.radio.mute.store(true, Ordering::Relaxed);
    let (reports, lines) = (
        planes.reports(),
        planes.watchdog_stats(0).unwrap().totals().lines,
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(planes.reports(), reports);
    assert_eq!(planes.watchdog_stats(0).unwrap().totals().lines, lines);
}

#[tokio::test]
async fn only_our_own_adapter_can_lose_the_session() {
    for kind in [
        EventKind::Unplugged,
        EventKind::FwFault,
        EventKind::UsbStall,
    ] {
        let s = rig(ADAPTER_AUTO).await.unwrap().session;
        let ev = |id| client::AdapterEvent {
            id,
            kind,
            detail: 0,
        };
        assert!(!s.note_event(&ev(s.adapter.id + 1)), "{kind:?}");
        assert!(!s.adapter_lost(), "{kind:?} on another adapter");
        assert!(s.note_event(&ev(s.adapter.id)), "{kind:?}");
        assert!(s.adapter_lost(), "{kind:?} on ours");
    }
}

#[tokio::test]
async fn an_mcs_change_moves_only_the_data_plane() {
    let mut r = rig(ADAPTER_AUTO).await.unwrap();
    let planes = drone(&mut r).await;
    let mut ctl = control::UserspaceControl::new(Arc::new(r.session), planes, WfbConfig::default());
    assert!(ctl.set_mcs(4).await);
    // A width change keeps the MCS the controller chose.
    let wide = LinkPhy {
        width_mhz: 40,
        ..LinkPhy::BASELINE
    };
    assert!(ctl.set_data_phy(wide).await);
    // An aux plane opened now starts at its own rate too.
    ctl.planes().add_tx(tx_plane("aux", 2)).await.unwrap();
    for port in [0, 1, 2] {
        offer(ctl.planes(), port).await;
    }

    let mut rates = std::collections::BTreeMap::new();
    while rates.len() < 3 {
        let t = tokio::time::timeout(Duration::from_secs(5), r.tx_frames.recv())
            .await
            .unwrap()
            .unwrap();
        let port = channel_id_of(&t.mpdu).unwrap() as u8;
        rates.insert(port, (t.rate, t.width_mhz));
    }
    assert_eq!(
        rates.into_iter().collect::<Vec<_>>(),
        [(0, (4, 40)), (1, (1, 20)), (2, (1, 20))]
    );
}

/// A respawn brings the group up on the tier the ladder reached: the video
/// starts there, the lanes under it at the floor rate all the same.
#[test]
fn control_mcs_never_follows_the_data_tier() {
    for mcs in [0, 3, 5, 7] {
        let cfg = crate::process::data_cfg_from_retained(&WfbConfig::default(), 4, 12, mcs);
        let (tx, _) = drone_planes(&cfg);
        let (aux, _) = aux_planes(&cfg);
        let started: Vec<_> = tx.iter().chain([&aux]).map(|p| (p.name, p.mcs)).collect();
        assert_eq!(
            started,
            [
                ("data", mcs),
                ("control", CONTROL_MCS),
                ("aux", CONTROL_MCS)
            ]
        );
    }
}

#[test]
fn every_plane_but_video_and_mesh_goes_ahead_of_queued_frames() {
    let priority = |port| {
        let frame = OutFrame {
            mpdu: vec![0; 24],
            rate: rate(),
        };
        tx_msg(1, frame, port).flags & TX_FLAG_PRIORITY != 0
    };
    assert!(priority(1) && priority(2) && priority(3));
    assert!(!priority(0) && !priority(MESH_PORT));
}
