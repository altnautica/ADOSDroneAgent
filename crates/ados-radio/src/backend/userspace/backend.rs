//! [`RadioBackend`] over the radio driver daemon.

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use ados_radio_wire::{AdapterInfo, AdapterState};
use ados_wfb_engine::load_keypair;
use tokio::task::JoinHandle;

use super::control::UserspaceControl;
use super::planes::{RxLinks, UserspacePlanes};
use super::{drone_planes, rate_from_cfg, Session};
use crate::adapter::{DetectedAdapter, WifiAdapterInfo};
use crate::backend::{
    BackendAvailability, BackendKind, BringUp, Detection, LivePlanes, PlaneStats, RadioBackend,
    RadioError, RadioInfo, Selected,
};
use crate::cmdsock::TxPowerState;
use crate::config::WfbConfig;
use crate::link_quality::{LinkStats, UplinkAggregator, UplinkPlane};
use crate::paths::WFB_TX_KEY;
use crate::process::{plane_handle, PlaneHandle};
use crate::reg_gate::Posture;

/// The daemon's socket path.
pub fn radiod_socket() -> String {
    ados_protocol::paths::radiod_sock()
        .to_string_lossy()
        .into_owned()
}

/// The daemon's adapter list over a short-lived connection; empty when the
/// daemon is not reachable.
pub async fn daemon_adapters() -> Vec<AdapterInfo> {
    let socket = radiod_socket();
    tokio::task::spawn_blocking(move || probe::adapters(&socket))
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Ask the daemon, synchronously, whether an adapter `cfg.adapter` selects is
/// free. Opens nothing.
pub fn probe_userspace(cfg: &WfbConfig) -> BackendAvailability {
    probe::adapters(&radiod_socket()).map_or(
        BackendAvailability::Unavailable("radio driver daemon not reachable"),
        |list| match super::pick_adapter(&list, &cfg.adapter) {
            Some(a) if a.state == AdapterState::Free => BackendAvailability::Ready,
            Some(_) => BackendAvailability::Unavailable("selected adapter is in use"),
            None => BackendAvailability::Unavailable("no RTL8812EU adapter on the radio driver"),
        },
    )
}

struct Live {
    session: Arc<Session>,
    planes: PlaneHandle,
    link: Arc<tokio::sync::Mutex<LinkStats>>,
    /// The uplink fold and the adapter event watcher.
    tasks: [JoinHandle<()>; 2],
}

/// Userspace USB backend: the adapter through the daemon, the planes on the
/// in-process engine.
pub struct UserspaceUsbBackend {
    cfg: WfbConfig,
    live: StdMutex<Option<Live>>,
}

impl UserspaceUsbBackend {
    pub fn new(cfg: WfbConfig) -> Self {
        Self {
            cfg,
            live: StdMutex::new(None),
        }
    }

    fn session(&self) -> Result<Arc<Session>, RadioError> {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| Arc::clone(&l.session))
            .ok_or(RadioError::NotUp)
    }

    /// Stop the planes and the uplink fold, and hand the adapter back.
    async fn release(&self) {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(live) = live else { return };
        live.tasks.iter().for_each(JoinHandle::abort);
        live.planes.lock().await.kill_all().await;
        let close = ados_radio_wire::Msg::CloseAdapter {
            id: live.session.adapter.id,
        };
        if let Err(e) = live.session.client.request(close).await {
            tracing::warn!(error = %e, "radio.userspace.close_failed");
        }
    }

    async fn apply_power(session: &Session, tx: &TxPowerState, region: &Posture) -> Option<i8> {
        let want = if region.is_unrestricted() {
            tx.requested()
        } else {
            tx.requested().min(tx.max_dbm())
        };
        let applied = session
            .set_tx_power(i16::from(want) * 4)
            .await
            .ok()
            .map(|(applied, _)| (applied / 4) as i8);
        tx.record_applied(applied);
        applied
    }
}

fn io(e: impl std::fmt::Display) -> RadioError {
    RadioError::PlanesNotStarted(std::io::Error::other(e.to_string()))
}

/// The posture's pinned ISO country, if any.
fn pinned_country(region: &Posture) -> Option<[u8; 2]> {
    let d = region.domain_to_set.as_bytes();
    (d.len() == 2 && !region.is_unrestricted()).then(|| [d[0], d[1]])
}

#[async_trait::async_trait]
impl RadioBackend for UserspaceUsbBackend {
    type Planes = LivePlanes;

    fn kind(&self) -> BackendKind {
        BackendKind::UserspaceUsb
    }

    fn probe(cfg: &WfbConfig) -> BackendAvailability {
        probe_userspace(cfg)
    }

    async fn bring_up(&self, req: BringUp<'_>) -> Result<LivePlanes, RadioError> {
        let mut session = Session::open(
            &radiod_socket(),
            &self.cfg.adapter,
            pinned_country(req.region),
        )
        .await
        .map_err(io)?;
        session
            .set_channel(req.channel, 20, false)
            .await
            .map_err(|_| RadioError::ChannelNotLanded {
                channel: req.channel,
            })?;
        let tx_dbm = Self::apply_power(&session, req.tx_power, req.region)
            .await
            .ok_or(RadioError::NotRadiating {
                channel: req.channel,
            })?;
        let key = load_keypair(Path::new(WFB_TX_KEY)).map_err(io)?;
        let rx = session.take_rx().ok_or(RadioError::NotUp)?;
        let mut events = session.take_events().ok_or(RadioError::NotUp)?;
        let (tx_planes, rx_planes) = drone_planes(req.cfg);
        let adapter = session.adapter.id;
        let planes = UserspacePlanes::start(
            Arc::clone(&session.client),
            rx,
            adapter,
            &key,
            rate_from_cfg(req.cfg),
            &tx_planes,
            &rx_planes,
        )
        .await
        .map_err(io)?;
        tracing::info!(
            adapter = %session.adapter.bus_path,
            daemon = %session.client.daemon_version(),
            channel = req.channel,
            tx_dbm,
            "radio.userspace.up"
        );
        let session = Arc::new(session);
        let uplink = tokio::spawn(uplink_loop(planes.rx_links(), Arc::clone(&req.link)));
        let watch_session = Arc::clone(&session);
        let watcher = tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                watch_session.note_event(&ev);
            }
        });
        let processes = plane_handle(UserspaceControl::new(
            Arc::clone(&session),
            planes,
            req.cfg.clone(),
        ));
        *self.live.lock().unwrap_or_else(|e| e.into_inner()) = Some(Live {
            session,
            planes: Arc::clone(&processes),
            link: req.link,
            tasks: [uplink, watcher],
        });
        Ok(LivePlanes { processes, tx_dbm })
    }

    async fn retune(&self, channel: u8, _region: &Posture) -> Result<(), RadioError> {
        self.session()?
            .set_channel(channel, 20, true)
            .await
            .map_err(|_| RadioError::ChannelNotLanded { channel })
    }

    async fn restore_radiating(
        &self,
        channel: u8,
        region: &Posture,
        tx_power: &TxPowerState,
    ) -> Result<i8, RadioError> {
        let session = self.session()?;
        session
            .set_channel(channel, 20, false)
            .await
            .map_err(|_| RadioError::ChannelNotLanded { channel })?;
        Self::apply_power(&session, tx_power, region)
            .await
            .ok_or(RadioError::NotRadiating { channel })
    }

    /// The planes do not depend on the channel; nothing to restart.
    async fn restart_planes(&self) -> Result<(), RadioError> {
        self.session().map(|_| ())
    }

    async fn stop_planes(&self) -> Result<(), RadioError> {
        self.release().await;
        Ok(())
    }

    async fn plane_stats(&self) -> PlaneStats {
        let handles = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| (Arc::clone(&l.planes), Arc::clone(&l.link)));
        let Some((planes, link)) = handles else {
            return PlaneStats::default();
        };
        let data_tx_bytes = Some(planes.lock().await.data_stats().totals().bytes_injected);
        let last_valid_rx = link.lock().await.measured_at;
        PlaneStats {
            data_tx_bytes,
            last_valid_rx,
            ..PlaneStats::default()
        }
    }

    /// Stop the planes and hand the adapter back to the daemon.
    async fn shut_down(&self) -> Result<(), RadioError> {
        self.release().await;
        Ok(())
    }

    /// The daemon's adapter list, the one `video.wfb.adapter` selects, and the
    /// channel sets of the host's global regulatory domain (the daemon's
    /// adapters have no kernel PHY to ask).
    async fn detect(&self, cfg: &WfbConfig) -> Detection {
        let list = daemon_adapters().await;
        let scanned: Vec<WifiAdapterInfo> = list.iter().map(scanned_record).collect();
        let selected = match super::pick_adapter(&list, &cfg.adapter) {
            Some(a) if a.state == AdapterState::Free => {
                let (enabled, dfs) = crate::adapter::global_channel_sets().await;
                Some(Selected {
                    adapter: detected(a),
                    enabled,
                    dfs,
                })
            }
            _ => None,
        };
        Detection {
            compatible: scanned.len(),
            scanned,
            selected,
        }
    }

    /// The channel the daemon last confirmed, the power it read back from the
    /// chip, and its last retune time.
    async fn read_info(&self) -> RadioInfo {
        let Ok(session) = self.session() else {
            return RadioInfo::default();
        };
        let stats = session.stats().await.ok();
        RadioInfo {
            channel: session.channel(),
            txpower_dbm: session.readback_qdbm().map(|q| f32::from(q) / 4.0),
            daemon_version: Some(session.client.daemon_version().to_owned()),
            hop_us_last: stats.filter(|s| s.retunes > 0).map(|s| s.retune_us_last),
        }
    }

    /// The daemon runs no survey yet: a flat ranking, so the hop picks the
    /// next enabled channel.
    async fn scan_channels(&self) -> Vec<(u8, u32)> {
        crate::channel::unranked_channels()
    }

    /// Nothing to restore: no scan left the adapter.
    async fn restore_after_scan(&self, _channel: u8) {}
}

const CHIPSET: &str = "RTL8812EU";
const DRIVER: &str = "ados-radiod";

/// The adapter as the selection and the sidecars see it. The daemon's USB
/// topology path stands in for an interface name.
pub fn detected(a: &AdapterInfo) -> DetectedAdapter {
    DetectedAdapter {
        ifname: a.bus_path.clone(),
        mac: None,
        usb_path: Some(a.bus_path.clone()),
        driver: DRIVER.to_owned(),
        chipset: CHIPSET.to_owned(),
        verified: true,
        usb_speed_mbps: None,
        usb_degraded: false,
    }
}

pub fn scanned_record(a: &AdapterInfo) -> WifiAdapterInfo {
    WifiAdapterInfo {
        interface_name: a.bus_path.clone(),
        driver: DRIVER.to_owned(),
        chipset: CHIPSET.to_owned(),
        supports_monitor: true,
        current_mode: None,
        phy: String::new(),
        usb_vid: Some(a.vid),
        usb_pid: Some(a.pid),
        usb_speed_mbps: None,
        is_wfb_compatible: true,
        capabilities: Vec::new(),
    }
}

/// Fold the uplink receive planes' per-second blocks into the shared link
/// block, the way the process path folds each uplink receiver's stats lines.
async fn uplink_loop(links: RxLinks, link: Arc<tokio::sync::Mutex<LinkStats>>) {
    const PLANES: [(u8, UplinkPlane); 2] = [(1, UplinkPlane::Control), (3, UplinkPlane::Aux)];
    let mut agg = UplinkAggregator::new();
    let mut seen = [0u64; 2];
    let mut open = [false; 2];
    let mut iv = tokio::time::interval(Duration::from_secs(1));
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        iv.tick().await;
        for (i, (port, plane)) in PLANES.into_iter().enumerate() {
            let block = match links.latest(port) {
                Some((seq, stats)) if seq != seen[i] => {
                    seen[i] = seq;
                    open[i] = true;
                    agg.observe(plane, stats, Instant::now())
                }
                None if open[i] && !links.has_plane(port) => {
                    seen[i] = 0;
                    open[i] = false;
                    agg.plane_closed(plane, Instant::now())
                }
                _ => continue,
            };
            *link.lock().await = block;
        }
    }
}

#[cfg(unix)]
mod probe {
    use ados_radio_wire::{decode, encode, AdapterInfo, Msg, PROTO_VERSION};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// Hello + ListAdapters over a short-lived blocking connection.
    pub fn adapters(path: &str) -> Option<Vec<AdapterInfo>> {
        let mut s = UnixStream::connect(path).ok()?;
        s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
        s.set_write_timeout(Some(Duration::from_millis(500))).ok()?;
        let mut out = Vec::new();
        encode(
            &Msg::Hello {
                proto: PROTO_VERSION,
                client: "ados-radio-probe".into(),
            },
            &mut out,
        );
        encode(&Msg::ListAdapters, &mut out);
        s.write_all(&out).ok()?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut seen_hello = false;
        loop {
            while let Ok((m, used)) = decode(&buf) {
                buf.drain(..used);
                match m {
                    Msg::HelloAck { .. } => seen_hello = true,
                    Msg::AdapterList(l) if seen_hello => return Some(l),
                    Msg::Error { .. } => return None,
                    _ => {}
                }
            }
            let n = s.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }
}

#[cfg(not(unix))]
mod probe {
    use ados_radio_wire::AdapterInfo;

    /// The agent's radio service runs on Linux; elsewhere the desktop link
    /// service talks to the daemon instead.
    pub fn adapters(_path: &str) -> Option<Vec<AdapterInfo>> {
        None
    }
}
