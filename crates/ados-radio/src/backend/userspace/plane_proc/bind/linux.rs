//! The bind tunnel's Linux half: the TUN device and the bridge between it
//! and the engine `Tunnel` on the radio driver.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use ados_radio_wire::{FwKind, Msg, RegMode, SecOffset, RX_FLAG_CRC_OK};
use ados_wfb_engine::{
    load_keypair, FrameType, OutFrame, RxConfig, RxMeta, Tunnel, TxConfig, AGG_TIMEOUT, TUN_MTU,
};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

use super::super::{chains, channel_filter, connect, lost, tx_msg};
use super::{configured_channel, link_id, profile, rate, BindProfile, BIND_KEY};
use crate::backend::userspace::pick_adapter;
use crate::config::WfbConfig;
use crate::reg_gate::Posture;

const IFF_TUN: i16 = 0x0001;
const IFF_NO_PI: i16 = 0x1000;
const TUNSETIFF: u64 = 0x4004_54ca;

/// `struct ifreq` for `TUNSETIFF`: the name, then the flags.
#[repr(C)]
struct IfReq {
    name: [u8; 16],
    flags: i16,
    _pad: [u8; 22],
}

/// Create (or attach to) the TUN interface `name`, non-blocking.
fn open_tun(name: &str) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open("/dev/net/tun")?;
    let mut req = IfReq {
        name: [0; 16],
        flags: IFF_TUN | IFF_NO_PI,
        _pad: [0; 22],
    };
    req.name[..name.len()].copy_from_slice(name.as_bytes());
    // SAFETY: TUNSETIFF reads and writes one `ifreq` the pointer refers to,
    // which outlives the call.
    let rc = unsafe { nix::libc::ioctl(file.as_raw_fd(), TUNSETIFF as _, &mut req) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

async fn ip(args: &[&str]) -> Result<(), String> {
    let out = tokio::process::Command::new("ip")
        .args(args)
        .output()
        .await
        .map_err(|e| format!("ip: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "ip {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Address the interface and bring it up at the tunnel MTU.
async fn configure(p: BindProfile) -> Result<(), String> {
    let mtu = TUN_MTU.to_string();
    ip(&["addr", "replace", p.ifaddr, "dev", p.ifname]).await?;
    ip(&["link", "set", p.ifname, "mtu", &mtu, "up"]).await
}

/// The pinned country of the operating-region posture, `None` when
/// unrestricted.
fn country(posture: &Posture) -> Option<[u8; 2]> {
    let d = posture.domain_to_set.as_bytes();
    (d.len() == 2 && !posture.is_unrestricted()).then(|| [d[0], d[1]])
}

pub async fn run(role: &str) -> Result<(), String> {
    let p = profile(role)?;
    let config_path = ados_protocol::paths::config_path();
    let cfg = WfbConfig::load_from(&config_path);
    let posture = Posture::load(&config_path);
    let channel = configured_channel();
    let key = load_keypair(Path::new(BIND_KEY)).map_err(|e| format!("{BIND_KEY}: {e}"))?;

    let file = open_tun(p.ifname).map_err(|e| format!("tun {}: {e}", p.ifname))?;
    // SAFETY: the `File` moves into the `AsyncFd` and owns its descriptor
    // for the `AsyncFd`'s whole life; `as_raw_fd` always returns it.
    let tun = unsafe { AsyncFd::register_with_interest(file, Interest::READABLE) }
        .map_err(|e| format!("tun {}: {e}", p.ifname))?;
    configure(p).await?;

    let (client, mut pushes) = connect(format!("wfb-bind-{role}")).await?;
    let list = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let id = pick_adapter(
        &list,
        &cfg.adapter,
        &crate::backend::userspace::reserved_paths(),
    )
    .map(|a| a.id)
    .ok_or_else(|| format!("no RTL8812EU adapter matches {:?}", cfg.adapter))?;
    let request = async |m: Msg, what: &str| match client.request(m).await {
        Ok(Msg::Ok { .. } | Msg::OpenAck { .. } | Msg::TxPowerAck { .. }) => Ok(()),
        other => Err(format!("{what}: {other:?}")),
    };
    request(
        Msg::OpenAdapter {
            id,
            fw: FwKind::Normal,
            rx: true,
            tx: true,
        },
        "open",
    )
    .await?;
    let (mode, cc) = match country(&posture) {
        Some(c) => (RegMode::Pinned, c),
        None => (RegMode::Unrestricted, *b"00"),
    };
    request(
        Msg::SetRegulatory {
            id,
            mode,
            country: cc,
        },
        "regulatory",
    )
    .await?;
    let sec = SecOffset::None;
    request(
        Msg::SetChannel {
            id,
            number: channel,
            width_mhz: 20,
            sec,
            fast: false,
        },
        "channel",
    )
    .await?;
    let dbm = if posture.is_unrestricted() {
        cfg.tx_power_dbm
    } else {
        cfg.tx_power_dbm.min(cfg.tx_power_max_dbm)
    };
    request(
        Msg::SetTxPower {
            id,
            qdbm: i16::from(dbm) * 4,
        },
        "power",
    )
    .await?;
    let (mask, value) = channel_filter(ados_wfb_engine::channel_id(link_id(), p.rx_port));
    request(Msg::SubscribeRx { id, mask, value }, "subscribe").await?;

    let tx = TxConfig {
        link_id: link_id(),
        radio_port: p.tx_port,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        frame_type: FrameType::Data,
        rate: rate(),
    };
    let rx = RxConfig {
        link_id: link_id(),
        radio_port: p.rx_port,
    };
    let mut tunnel = Tunnel::new(tx, rx, &key).map_err(|e| format!("link engine: {e}"))?;
    tracing::info!(role, channel, ifname = p.ifname, "bind tunnel up");

    let mut frames: Vec<OutFrame> = Vec::new();
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut buf = vec![0u8; 65536];
    let mut tick = tokio::time::interval(AGG_TIMEOUT.min(Duration::from_millis(5)));
    let send = |frames: &mut Vec<OutFrame>| {
        for f in frames.drain(..) {
            client.send_tx(tx_msg(id, f, 0));
        }
    };
    loop {
        tokio::select! {
            ready = tun.readable() => {
                let mut guard = ready.map_err(|e| e.to_string())?;
                match guard.try_io(|f| (&mut f.get_ref()).read(&mut buf)) {
                    Ok(Ok(n)) => {
                        tunnel.send(Instant::now(), &buf[..n], &mut frames);
                        send(&mut frames);
                    }
                    Ok(Err(e)) => return Err(format!("tun read: {e}")),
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
                let meta = RxMeta {
                    rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
                    snr_db: chains(&m.snr_db, 0),
                    adapter: m.id,
                    tsf_us: m.tsf_us,
                };
                tunnel.on_frame(&m.mpdu, &meta, &mut packets);
                for pkt in packets.drain(..) {
                    // A full TUN queue drops the packet; IP above retries.
                    let _ = (&mut tun.get_ref()).write(&pkt);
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
