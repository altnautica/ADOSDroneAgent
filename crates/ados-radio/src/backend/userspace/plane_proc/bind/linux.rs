//! The bind tunnel's Linux half: the TUN device and the bridge between it
//! and the engine `Tunnel` on the radio driver.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use ados_radio_wire::RX_FLAG_CRC_OK;
use ados_wfb_engine::{OutFrame, RxMeta, AGG_TIMEOUT, TUN_MTU};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

use super::super::tun_linux::{self, ip, Kind};
use super::super::{chains, lost};
use super::{profile, radio, BindProfile};

/// Address the interface and bring it up at the tunnel MTU.
async fn configure(p: BindProfile) -> Result<(), String> {
    let mtu = TUN_MTU.to_string();
    ip(&["addr", "replace", p.ifaddr, "dev", p.ifname]).await?;
    ip(&["link", "set", p.ifname, "mtu", &mtu, "up"]).await
}

pub async fn run(role: &str) -> Result<(), String> {
    let p = profile(role)?;
    let file =
        tun_linux::open(p.ifname, Kind::Tun).map_err(|e| format!("tun {}: {e}", p.ifname))?;
    // SAFETY: the `File` moves into the `AsyncFd` and owns its descriptor
    // for the `AsyncFd`'s whole life; `as_raw_fd` always returns it.
    let tun = unsafe { AsyncFd::register_with_interest(file, Interest::READABLE) }
        .map_err(|e| format!("tun {}: {e}", p.ifname))?;
    configure(p).await?;

    let mut r = radio::open(p, format!("wfb-bind-{role}")).await?;
    let id = r.id;
    tracing::info!(
        role,
        channel = r.channel,
        ifname = p.ifname,
        "bind tunnel up"
    );

    let mut frames: Vec<OutFrame> = Vec::new();
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut buf = vec![0u8; 65536];
    let mut tick = tokio::time::interval(AGG_TIMEOUT.min(Duration::from_millis(5)));
    loop {
        tokio::select! {
            ready = tun.readable() => {
                let mut guard = ready.map_err(|e| e.to_string())?;
                match guard.try_io(|f| (&mut f.get_ref()).read(&mut buf)) {
                    Ok(Ok(n)) => {
                        r.tunnel.send(Instant::now(), &buf[..n], &mut frames);
                        r.send(&mut frames);
                    }
                    Ok(Err(e)) => return Err(format!("tun read: {e}")),
                    Err(_would_block) => {}
                }
            }
            _ = tick.tick() => {
                r.tunnel.tick(Instant::now(), &mut frames);
                r.send(&mut frames);
            }
            m = r.pushes.rx.recv() => {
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
                r.tunnel.on_frame(&m.mpdu, &meta, &mut packets);
                for pkt in packets.drain(..) {
                    // A full TUN queue drops the packet; IP above retries.
                    let _ = (&mut tun.get_ref()).write(&pkt);
                }
            }
            ev = r.pushes.events.recv() => match ev {
                Some(ev) if ev.id == id && lost(ev.kind) => {
                    return Err(format!("adapter {} lost ({:?})", ev.id, ev.kind));
                }
                Some(_) => {}
                None => return Err("radio driver connection closed".into()),
            },
        }
    }
}
