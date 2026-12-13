//! The mesh carrier's Linux half: the TAP interface and the bridge between it
//! and the engine streams on the radio driver, one receive tunnel per peer.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use ados_radio_wire::{FwKind, Msg, SecOffset, RX_FLAG_CRC_OK};
use ados_wfb_engine::frame::channel_id_of;
use ados_wfb_engine::{
    load_keypair, FrameType, KeyPair, OutFrame, RxConfig, RxMeta, Tunnel, TxConfig, AGG_TIMEOUT,
};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

use super::super::tun_linux::{self, ip, Kind};
use super::super::{chains, connect, lost, posture_region, tx_msg};
use super::{
    in_mesh_window, node_link_id, port_filter, rate, tap_mtu, MeshArgs, MeshRadio, MAX_PEERS,
    MESH_IFNAME, MESH_PORT,
};
use crate::backend::userspace::client::RadiodClient;
use crate::config::WfbConfig;
use crate::reg_gate::Posture;

/// Frames a shared adapter holds for its next mesh window.
const MAX_HELD: usize = 256;

async fn request(client: &RadiodClient, m: Msg, what: &str) -> Result<(), String> {
    match client.request(m).await {
        Ok(Msg::Ok { .. } | Msg::OpenAck { .. } | Msg::TxPowerAck { .. }) => Ok(()),
        other => Err(format!("{what}: {other:?}")),
    }
}

/// Take control of a dedicated mesh adapter: the operating region, the
/// channel at 20 MHz, the configured power within the regulatory cap.
async fn control(
    client: &RadiodClient,
    id: u32,
    channel: u8,
    cfg: &WfbConfig,
    posture: &Posture,
) -> Result<(), String> {
    let (mode, country) = posture_region(posture);
    let reg = Msg::SetRegulatory { id, mode, country };
    request(client, reg, "regulatory").await?;
    let tune = Msg::SetChannel {
        id,
        number: channel,
        width_mhz: 20,
        sec: SecOffset::None,
        fast: false,
    };
    request(client, tune, "channel").await?;
    let dbm = if posture.is_unrestricted() {
        cfg.tx_power_dbm
    } else {
        cfg.tx_power_dbm.min(cfg.tx_power_max_dbm)
    };
    let qdbm = i16::from(dbm) * 4;
    request(client, Msg::SetTxPower { id, qdbm }, "power").await
}

fn tx_config(link_id: u32) -> TxConfig {
    TxConfig {
        link_id,
        radio_port: MESH_PORT,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        frame_type: FrameType::Data,
        rate: rate(),
    }
}

/// A peer's receive tunnel and when it last delivered.
struct Peer {
    tunnel: Tunnel,
    heard: Instant,
}

/// The receive tunnel for `link`, created on the peer's first frame; the
/// longest-quiet peer is dropped when [`MAX_PEERS`] are held.
fn peer<'a>(
    peers: &'a mut HashMap<u32, Peer>,
    link: u32,
    key: &KeyPair,
) -> Result<&'a mut Peer, String> {
    if !peers.contains_key(&link) && peers.len() >= MAX_PEERS {
        if let Some(&quiet) = peers.iter().min_by_key(|(_, p)| p.heard).map(|(l, _)| l) {
            peers.remove(&quiet);
        }
    }
    match peers.entry(link) {
        Entry::Occupied(e) => Ok(e.into_mut()),
        Entry::Vacant(e) => {
            let rx = RxConfig {
                link_id: link,
                radio_port: MESH_PORT,
            };
            // The transmit half of a peer tunnel is never used.
            let tunnel =
                Tunnel::new(tx_config(link), rx, key).map_err(|e| format!("link engine: {e}"))?;
            tracing::info!(link = format_args!("{link:06x}"), "mesh_peer_heard");
            Ok(e.insert(Peer {
                tunnel,
                heard: Instant::now(),
            }))
        }
    }
}

pub async fn run(a: &MeshArgs) -> Result<(), String> {
    let config_path = ados_protocol::paths::config_path();
    let cfg = WfbConfig::load_from(&config_path);
    let posture = Posture::load(&config_path);
    let key = load_keypair(&a.key).map_err(|e| format!("{}: {e}", a.key.display()))?;
    let own = node_link_id(&a.mesh_id, &a.device_id);

    let file =
        tun_linux::open(MESH_IFNAME, Kind::Tap).map_err(|e| format!("tap {MESH_IFNAME}: {e}"))?;
    // SAFETY: the `File` moves into the `AsyncFd` and owns its descriptor
    // for the `AsyncFd`'s whole life; `as_raw_fd` always returns it.
    let tap = unsafe { AsyncFd::register_with_interest(file, Interest::READABLE) }
        .map_err(|e| format!("tap {MESH_IFNAME}: {e}"))?;
    let mtu = tap_mtu().to_string();
    ip(&["link", "set", MESH_IFNAME, "mtu", &mtu, "up"]).await?;

    let (client, mut pushes) = connect("wfb-mesh".into()).await?;
    let id = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l
            .iter()
            .find(|x| x.bus_path == a.adapter)
            .map(|x| x.id)
            .ok_or_else(|| format!("radio driver has no adapter at {}", a.adapter))?,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let open = Msg::OpenAdapter {
        id,
        fw: FwKind::Normal,
        rx: true,
        tx: true,
    };
    request(&client, open, "open").await?;
    let share = match a.radio {
        MeshRadio::Dedicated { channel } => {
            control(&client, id, channel, &cfg, &posture).await?;
            None
        }
        // The video link controls a shared adapter: channel, power and
        // regulatory stay its own.
        MeshRadio::Shared { pct } => Some(pct),
    };
    let (mask, value) = port_filter(MESH_PORT);
    request(&client, Msg::SubscribeRx { id, mask, value }, "subscribe").await?;

    let own_rx = RxConfig {
        link_id: own,
        radio_port: MESH_PORT,
    };
    let mut tunnel =
        Tunnel::new(tx_config(own), own_rx, &key).map_err(|e| format!("link engine: {e}"))?;
    let mut peers: HashMap<u32, Peer> = HashMap::new();
    tracing::info!(
        radio = ?a.radio,
        link = format_args!("{own:06x}"),
        ifname = MESH_IFNAME,
        "mesh carrier up"
    );

    let mut frames: Vec<OutFrame> = Vec::new();
    let mut held: VecDeque<OutFrame> = VecDeque::new();
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut buf = vec![0u8; 65536];
    let mut tick = tokio::time::interval(AGG_TIMEOUT.min(Duration::from_millis(5)));
    let epoch = Instant::now();
    // On a shared adapter frames wait for the mesh window; past a window's
    // worth the oldest are dropped (batman-adv and IP above retry).
    let mut send = |frames: &mut Vec<OutFrame>| {
        held.extend(frames.drain(..));
        let open = share.is_none_or(|pct| in_mesh_window(epoch.elapsed().as_millis() as u64, pct));
        if open {
            for f in held.drain(..) {
                client.send_tx(tx_msg(id, f, 0));
            }
        } else {
            while held.len() > MAX_HELD {
                held.pop_front();
            }
        }
    };
    loop {
        tokio::select! {
            ready = tap.readable() => {
                let mut guard = ready.map_err(|e| e.to_string())?;
                match guard.try_io(|f| (&mut f.get_ref()).read(&mut buf)) {
                    Ok(Ok(n)) => {
                        tunnel.send(Instant::now(), &buf[..n], &mut frames);
                        send(&mut frames);
                    }
                    Ok(Err(e)) => return Err(format!("tap read: {e}")),
                    Err(_would_block) => {}
                }
            }
            _ = tick.tick() => {
                tunnel.tick(Instant::now(), &mut frames);
                send(&mut frames);
            }
            m = pushes.rx.recv() => {
                let Some(m) = m else { return Err("radio driver connection closed".into()) };
                if m.id != id || m.flags & RX_FLAG_CRC_OK == 0 {
                    continue;
                }
                let Some(link) = channel_id_of(&m.mpdu).map(|c| c >> 8) else { continue };
                if link == own {
                    continue;
                }
                let meta = RxMeta {
                    rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
                    snr_db: chains(&m.snr_db, 0),
                    adapter: m.id,
                    tsf_us: m.tsf_us,
                };
                let p = peer(&mut peers, link, &key)?;
                p.tunnel.on_frame(&m.mpdu, &meta, &mut packets);
                if !packets.is_empty() {
                    p.heard = Instant::now();
                }
                for pkt in packets.drain(..) {
                    // A full TAP queue drops the frame; batman-adv retries.
                    let _ = (&mut tap.get_ref()).write(&pkt);
                }
            }
            ev = pushes.events.recv() => match ev {
                Some(ev) if ev.id == id && lost(ev.kind) => {
                    return Err(format!("adapter {} lost ({:?})", ev.id, ev.kind));
                }
                Some(_) => {}
                None => return Err("radio driver connection closed".into()),
            },
        }
    }
}
