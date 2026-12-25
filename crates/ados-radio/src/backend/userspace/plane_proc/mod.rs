//! One data plane as its own process over the radio driver daemon: the
//! stand-in for one `wfb_rx` or `wfb_tx` where the agent supervises planes as
//! processes (the ground receive chain). It takes the same options, prints
//! the same per-interval stats lines and exits when its adapter is lost, so
//! the supervisor's liveness, stats and restart paths run unchanged.
//!
//! Several plane processes share one adapter: the backend's own connection
//! opened it first and controls its settings; a plane only receives (with a
//! filter on its channel id) or transmits.

pub mod bind;
pub mod cli;
pub mod mesh;
pub mod report;
#[cfg(target_os = "linux")]
mod tun_linux;

use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant};

use ados_radio_wire::{
    AdapterInfo, EventKind, FwKind, Msg, RateKind, RX_FLAG_CRC_OK, RX_MATCH_LEN,
};
use ados_wfb_engine::{
    channel_id, load_keypair, FrameType, OutFrame, RateSel, RxConfig, RxMeta, TxConfig, WfbRx,
    WfbTx,
};
use tokio::net::UdpSocket;

use super::backend::radiod_socket;
use super::client::{Pushes, RadiodClient};
use super::pick_adapter;
use super::planes::{on_air::radio_stats, tx_msg};
use cli::{Plane, RxArgs, TxArgs};
use report::{channel_mhz, RxReport, TxCounts, TxReport};

/// How often a transmit plane runs its timers (FEC block close, session
/// re-announce).
const TICK: Duration = Duration::from_millis(20);

/// Run the plane the command line describes until its adapter or the daemon
/// goes away. `bind <drone_bind|gs_bind>` runs the bind tunnel instead, and
/// `mesh ...` the raw mesh carrier ([`mesh::MeshArgs`]).
pub async fn run(args: &[String]) -> Result<(), String> {
    if let [cmd, role] = args {
        if cmd == "bind" {
            return bind::run(role).await;
        }
    }
    if args.first().is_some_and(|c| c == "mesh") {
        return mesh::run(&mesh::MeshArgs::parse(&args[1..])?).await;
    }
    match cli::parse(args)? {
        Plane::Rx(a) => run_rx(a).await,
        Plane::Tx(a) => run_tx(a).await,
    }
}

async fn connect(name: String) -> Result<(RadiodClient, Pushes), String> {
    RadiodClient::connect(&radiod_socket(), &name)
        .await
        .map_err(|e| format!("radio driver: {e}"))
}

/// Open the adapter `want` names on this connection (receive always, transmit
/// when asked). The radio stays configured by its controller.
async fn attach(client: &RadiodClient, want: &str, tx: bool) -> Result<AdapterInfo, String> {
    let list = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let info = pick_adapter(&list, want, &[])
        .cloned()
        .ok_or_else(|| format!("no RTL8812EU adapter matches {want:?}"))?;
    match client
        .request(Msg::OpenAdapter {
            id: info.id,
            fw: FwKind::Normal,
            rx: true,
            tx,
        })
        .await
    {
        Ok(Msg::OpenAck { .. }) => Ok(info),
        other => Err(format!("open {want}: {other:?}")),
    }
}

/// Receive filter on address 2: `'W' 'B'` and the plane's channel id.
fn channel_filter(cid: u32) -> ([u8; RX_MATCH_LEN], [u8; RX_MATCH_LEN]) {
    let (mut mask, mut value) = ([0u8; RX_MATCH_LEN], [0u8; RX_MATCH_LEN]);
    mask[10..16].fill(0xff);
    value[10..12].copy_from_slice(b"WB");
    value[12..16].copy_from_slice(&cid.to_be_bytes());
    (mask, value)
}

/// The regulatory mode and country an adapter takes under the
/// operating-region posture: pinned to its country, or unrestricted.
/// The configured link power in quarter dBm, inside the power budget
/// (`1..=tx_power_max_dbm`) under either posture: the budget guards the
/// adapter's supply, and the region's legal limit is the radio driver's to
/// apply once the posture's regulatory mode is set.
pub(crate) fn budget_qdbm(cfg: &ados_link_model::config::WfbConfig) -> i16 {
    let max = cfg.tx_power_max_dbm.max(crate::cmdsock::TX_POWER_MIN_DBM);
    i16::from(
        cfg.tx_power_dbm
            .clamp(crate::cmdsock::TX_POWER_MIN_DBM, max),
    ) * 4
}

pub(crate) fn posture_region(
    posture: &crate::reg_gate::Posture,
) -> (ados_radio_wire::RegMode, [u8; 2]) {
    match posture.pinned_country() {
        Some(c) => (ados_radio_wire::RegMode::Pinned, c),
        None => (ados_radio_wire::RegMode::Unrestricted, *b"00"),
    }
}

pub(crate) fn chains(v: &[i8], missing: i8) -> [i8; 2] {
    [
        v.first().copied().unwrap_or(missing),
        v.get(1).copied().unwrap_or(missing),
    ]
}

fn print_lines(lines: impl IntoIterator<Item = String>) {
    let mut out = std::io::stdout().lock();
    for l in lines {
        let _ = writeln!(out, "{l}");
    }
    let _ = out.flush();
}

/// Milliseconds since the plane started, the stats lines' timestamp.
fn ts(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

/// Whether an adapter event means the adapter is gone for this connection: it
/// was unplugged, or its chip or USB pipe stopped and the daemon reopens it.
pub(crate) fn lost(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::Unplugged | EventKind::FwFault | EventKind::UsbStall
    )
}

async fn run_rx(a: RxArgs) -> Result<(), String> {
    let (client, pushes) = connect(format!("wfb-plane-rx-p{}", a.radio_port)).await?;
    run_rx_on(client, pushes, a).await
}

async fn run_rx_on(client: RadiodClient, mut pushes: Pushes, a: RxArgs) -> Result<(), String> {
    let key = load_keypair(&a.key).map_err(|e| format!("key: {e}"))?;
    let cid = channel_id(a.link_id, a.radio_port);
    let (mask, value) = channel_filter(cid);
    let mut index_of: HashMap<u32, u32> = HashMap::new();
    for (i, want) in (0u32..).zip(&a.adapters) {
        let info = attach(&client, want, false).await?;
        match client
            .request(Msg::SubscribeRx {
                id: info.id,
                mask,
                value,
            })
            .await
        {
            Ok(Msg::Ok { .. }) => {}
            other => return Err(format!("subscribe {want}: {other:?}")),
        }
        index_of.insert(info.id, i);
    }
    let out = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    out.set_nonblocking(true).map_err(|e| e.to_string())?;
    out.connect((a.host.as_str(), a.udp_out))
        .map_err(|e| e.to_string())?;
    let mut wfb = WfbRx::new(
        RxConfig {
            link_id: a.link_id,
            radio_port: a.radio_port,
            epoch_floor: a.epoch_floor,
        },
        &key,
    );
    let mut report = RxReport::default();
    let mut payloads = Vec::new();
    let start = Instant::now();
    let mut iv = tokio::time::interval(Duration::from_millis(a.log_ms.max(1)));
    loop {
        tokio::select! {
            m = pushes.rx.recv() => {
                let Some(m) = m else { return Err("radio driver connection closed".into()) };
                let Some(&index) = index_of.get(&m.id) else { continue };
                if m.flags & RX_FLAG_CRC_OK == 0 {
                    continue;
                }
                let meta = RxMeta {
                    rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
                    snr_db: chains(&m.snr_db, 0),
                    adapter: m.id,
                    tsf_us: m.tsf_us,
                };
                let before = wfb.stats_ref().packets_received;
                wfb.on_frame(&m.mpdu, &meta, &mut payloads);
                if wfb.stats_ref().packets_received > before {
                    let mcs = if matches!(m.rate_kind, RateKind::Ht | RateKind::Vht) { m.rate } else { 0 };
                    report.note_decoded(index, channel_mhz(m.channel), mcs, m.width_mhz, &m.rssi_dbm, &m.snr_db);
                }
                for p in payloads.drain(..) {
                    // No listener or a full buffer drops the datagram, as
                    // `wfb_rx` does; decoding goes on.
                    let _ = out.send(&p);
                }
            }
            _ = iv.tick() => print_lines(report.lines(ts(start), wfb.stats_ref())),
            ev = pushes.events.recv() => match ev {
                Some(ev) if index_of.contains_key(&ev.id) && lost(ev.kind) => {
                    return Err(format!("adapter {} lost ({:?})", ev.id, ev.kind));
                }
                Some(_) => {}
                None => return Err("radio driver connection closed".into()),
            },
        }
    }
}

async fn run_tx(a: TxArgs) -> Result<(), String> {
    let (client, pushes) = connect(format!("wfb-plane-tx-p{}", a.radio_port)).await?;
    run_tx_on(client, pushes, a).await
}

async fn run_tx_on(client: RadiodClient, mut pushes: Pushes, a: TxArgs) -> Result<(), String> {
    let key = load_keypair(&a.key).map_err(|e| format!("key: {e}"))?;
    let info = attach(&client, &a.adapter, true).await?;
    let sock = UdpSocket::bind(("127.0.0.1", a.udp_in))
        .await
        .map_err(|e| format!("udp {}: {e}", a.udp_in))?;
    let rate = RateSel {
        mcs: a.mcs,
        width_mhz: a.bandwidth_mhz,
        sgi: a.short_gi,
        ldpc: a.ldpc,
        stbc: a.stbc,
        vht: false,
    };
    let mut wfb = WfbTx::new(
        TxConfig {
            link_id: a.link_id,
            radio_port: a.radio_port,
            fec_k: a.fec_k,
            fec_n: a.fec_n,
            fec_timeout_ms: a.fec_timeout_ms,
            frame_type: FrameType::Data,
            rate,
            epoch: a.epoch,
        },
        &key,
    )
    .map_err(|e| format!("link engine: {e}"))?;
    let mut counts = TxCounts::default();
    let mut report = TxReport::new(radio_stats(&client, info.id).await);
    let mut frames: Vec<OutFrame> = Vec::new();
    let mut buf = vec![0u8; 65536];
    let start = Instant::now();
    let mut tick = tokio::time::interval(TICK);
    let mut iv = tokio::time::interval(Duration::from_millis(a.log_ms.max(1)));
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The read of the adapter's counters in flight, and the plane's counts
    // when it was asked for. The plane keeps moving frames meanwhile.
    let mut asked = None;
    let send = |frames: &mut Vec<OutFrame>, counts: &mut TxCounts| {
        for f in frames.drain(..) {
            let len = f.mpdu.len() as u64;
            if client.send_tx(tx_msg(info.id, f, a.radio_port)) {
                counts.packets_queued += 1;
                counts.bytes_queued += len;
            } else {
                counts.packets_dropped += 1;
            }
        }
    };
    loop {
        tokio::select! {
            r = sock.recv(&mut buf) => {
                let n = r.map_err(|e| e.to_string())?;
                wfb.push(&buf[..n], &mut frames);
                send(&mut frames, &mut counts);
            }
            _ = tick.tick() => {
                wfb.tick(Instant::now(), &mut frames);
                send(&mut frames, &mut counts);
            }
            _ = iv.tick(), if asked.is_none() => {
                let s = wfb.stats();
                counts.fec_timeouts = s.fec_timeouts;
                counts.packets_in = s.packets_in;
                counts.bytes_in = s.bytes_in;
                counts.packets_truncated = s.packets_truncated;
                asked = Some((Box::pin(radio_stats(&client, info.id)), counts));
            }
            (radio, at) = async {
                match &mut asked {
                    Some((read, at)) => (read.await, *at),
                    None => std::future::pending().await,
                }
            } => {
                asked = None;
                // No answer, no line: the supervisor reads the silence.
                if let Some(radio) = radio {
                    print_lines([report.line(ts(start), at, radio)]);
                }
            }
            ev = pushes.events.recv() => match ev {
                Some(ev) if ev.id == info.id && lost(ev.kind) => {
                    return Err(format!("adapter {} lost ({:?})", ev.id, ev.kind));
                }
                Some(_) => {}
                None => return Err("radio driver connection closed".into()),
            },
        }
        if client.is_closed() {
            return Err("radio driver connection closed".into());
        }
    }
}

#[cfg(test)]
mod tests;
