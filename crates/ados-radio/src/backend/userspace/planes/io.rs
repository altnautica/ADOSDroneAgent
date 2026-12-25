//! The planes' tasks: UDP ingest, timers, per-second reports, and the
//! receive path from the daemon's frame stream.

use super::super::plane_proc::mesh::MESH_PORT;
use super::on_air::{on_air, radio_stats};
use super::*;

fn chains(v: &[i8], missing: i8) -> [i8; 2] {
    [
        v.first().copied().unwrap_or(missing),
        v.get(1).copied().unwrap_or(missing),
    ]
}

/// Per-packet power offset of control-plane frames: +3 dB over the data plane.
/// The radio driver bounds it by the regulatory headroom.
pub const CONTROL_POWER_OFFSET_QDB: i8 = 12;

/// Wire frame for one engine output frame on `adapter`, sent from the plane on
/// `radio_port` (the control plane, port 1, gets [`CONTROL_POWER_OFFSET_QDB`]).
/// Every plane but the bulk ones, video and mesh, goes ahead of queued frames.
pub(crate) fn tx_msg(adapter: u32, f: OutFrame, radio_port: u8) -> TxMsg {
    let r = f.rate;
    let mut flags = 0u16;
    if r.sgi {
        flags |= TX_FLAG_SGI;
    }
    if r.ldpc {
        flags |= TX_FLAG_LDPC;
    }
    if r.stbc {
        flags |= TX_FLAG_STBC;
    }
    if radio_port != DATA_RADIO_PORT && radio_port != MESH_PORT {
        flags |= TX_FLAG_PRIORITY;
    }
    TxMsg {
        id: adapter,
        flags,
        rate_kind: if r.vht { RateKind::Vht } else { RateKind::Ht },
        rate: r.mcs,
        nss: 1,
        width_mhz: r.width_mhz,
        power_offset_qdb: if radio_port == 1 {
            CONTROL_POWER_OFFSET_QDB
        } else {
            0
        },
        channel: 0,
        mpdu: Bytes::from(f.mpdu),
    }
}

fn send_frames(side: &TxSide, client: &RadiodClient, adapter: u32, frames: &mut Vec<OutFrame>) {
    for f in frames.drain(..) {
        side.counters.frames.fetch_add(1, Ordering::Relaxed);
        let len = f.mpdu.len() as u64;
        if client.send_tx(tx_msg(adapter, f, side.plane.radio_port)) {
            side.counters.frame_bytes.fetch_add(len, Ordering::Relaxed);
        } else {
            side.counters.frames_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) async fn udp_to_air(
    sock: UdpSocket,
    side: Arc<TxSide>,
    client: Arc<RadiodClient>,
    adapter: u32,
) {
    let mut buf = vec![0u8; 65_536];
    let mut frames = Vec::new();
    loop {
        let Ok(n) = sock.recv(&mut buf).await else {
            continue;
        };
        side.counters.datagrams.fetch_add(1, Ordering::Relaxed);
        side.counters
            .bytes_in
            .fetch_add(n as u64, Ordering::Relaxed);
        side.wfb.lock().await.push(&buf[..n], &mut frames);
        send_frames(&side, &client, adapter, &mut frames);
    }
}

pub(super) async fn tick_loop(tx: TxList, client: Arc<RadiodClient>, adapter: u32) {
    let mut iv = tokio::time::interval(TICK);
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut frames = Vec::new();
    loop {
        iv.tick().await;
        let now = Instant::now();
        for side in read(&tx) {
            side.wfb.lock().await.tick(now, &mut frames);
            send_frames(&side, &client, adapter, &mut frames);
        }
    }
}

/// Once a second, close each receive plane's link interval (one receiver stats
/// dump), save the session epoch it reached, and fold each transmit plane's
/// interval into its watchdog counters (the way the process planes fold one
/// transmitter stats line), counting as injected only what the adapter's own
/// counters show went out. A daemon that does not answer leaves the transmit
/// interval open and `reports` still, so the watchdogs see the silence. `radio`
/// is the adapter's counters from before any plane sent.
pub(super) async fn report_loop(
    tx: TxList,
    rx: RxList,
    reports: Arc<AtomicU64>,
    client: Arc<RadiodClient>,
    adapter: u32,
    mut radio: Option<StatsMsg>,
) {
    let mut iv = tokio::time::interval(Duration::from_secs(1));
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut queued = 0;
    loop {
        iv.tick().await;
        let now_iso = ados_link_model::link_quality::now_iso();
        for side in read(&rx) {
            let (stats, epoch) = {
                let wfb = side.wfb.lock().unwrap_or_else(|e| e.into_inner());
                (wfb.stats(), wfb.epoch())
            };
            side.epochs.accepted(epoch).await;
            side.link
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fold(stats, &now_iso);
        }
        // The daemon answers in order, so its counters cover the frames
        // counted here and none queued later.
        let sides: Vec<_> = read(&tx)
            .into_iter()
            .map(|side| {
                let c = &side.counters;
                let now = Reported {
                    datagrams: c.datagrams.load(Ordering::Relaxed),
                    bytes_in: c.bytes_in.load(Ordering::Relaxed),
                    frame_bytes: c.frame_bytes.load(Ordering::Relaxed),
                    frames_dropped: c.frames_dropped.load(Ordering::Relaxed),
                };
                (side, now)
            })
            .collect();
        let queued_now = client.tx_counts().0;
        let Some(radio_now) = radio_stats(&client, adapter).await else {
            continue;
        };
        let air = on_air(radio.as_ref(), &radio_now, queued_now - queued);
        radio = Some(radio_now);
        queued = queued_now;
        for (side, now) in sides {
            let mut prev = side.reported.lock().unwrap_or_else(|e| e.into_inner());
            // The daemon counts failures per adapter; the data plane, which
            // sends nearly every frame, carries them.
            let radio_drops = if side.plane.radio_port == DATA_RADIO_PORT {
                air.errors
            } else {
                0
            };
            side.stats.record(&TxPkt {
                packets_in: now.datagrams - prev.datagrams,
                bytes_in: now.bytes_in - prev.bytes_in,
                bytes_injected: air.share(now.frame_bytes - prev.frame_bytes),
                packets_dropped: now.frames_dropped - prev.frames_dropped + radio_drops,
            });
            *prev = now;
        }
        reports.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) async fn rx_loop(mut frames: mpsc::Receiver<RxMsg>, rx: RxList, adapter: u32) {
    let mut payloads = Vec::new();
    while let Some(m) = frames.recv().await {
        if m.id != adapter || m.flags & ados_radio_wire::RX_FLAG_CRC_OK == 0 {
            continue;
        }
        let meta = RxMeta {
            rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
            snr_db: chains(&m.snr_db, 0),
            adapter: m.id,
            tsf_us: m.tsf_us,
        };
        let sides = rx.read().unwrap_or_else(|e| e.into_inner());
        for side in sides.iter() {
            side.wfb.lock().unwrap_or_else(|e| e.into_inner()).on_frame(
                &m.mpdu,
                &meta,
                &mut payloads,
            );
            if !payloads.is_empty() {
                *side.last_valid.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                side.link
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .note_phy(m.rate_kind, m.rate, m.width_mhz);
            }
            for p in payloads.drain(..) {
                // A consumer that is not listening, or a full socket buffer,
                // drops the datagram; decoding goes on.
                let _ = side.out.send(&p);
            }
        }
    }
}
