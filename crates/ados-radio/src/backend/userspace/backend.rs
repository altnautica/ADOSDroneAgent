//! [`RadioBackend`] over the radio driver daemon.

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use ados_wfb_engine::load_keypair;

use super::control::UserspaceControl;
use super::planes::UserspacePlanes;
use super::{drone_planes, rate_from_cfg, Session};
use crate::backend::{
    BackendAvailability, BackendKind, BringUp, LivePlanes, PlaneStats, RadioBackend, RadioError,
};
use crate::cmdsock::TxPowerState;
use crate::config::WfbConfig;
use crate::paths::WFB_TX_KEY;
use crate::process::{plane_handle, PlaneHandle};
use crate::reg_gate::Posture;

/// The daemon's socket path.
pub fn radiod_socket() -> String {
    ados_protocol::paths::radiod_sock()
        .to_string_lossy()
        .into_owned()
}

/// Ask the daemon, synchronously, whether an adapter `cfg.adapter` selects is
/// free. Opens nothing.
pub fn probe_userspace(cfg: &WfbConfig) -> BackendAvailability {
    probe::adapters(&radiod_socket()).map_or(
        BackendAvailability::Unavailable("radio driver daemon not reachable"),
        |list| match super::pick_adapter(&list, &cfg.adapter) {
            Some(a) if a.state == ados_radio_wire::AdapterState::Free => BackendAvailability::Ready,
            Some(_) => BackendAvailability::Unavailable("selected adapter is in use"),
            None => BackendAvailability::Unavailable("no RTL8812EU adapter on the radio driver"),
        },
    )
}

struct Live {
    session: Arc<Session>,
    planes: PlaneHandle,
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
        let processes = plane_handle(UserspaceControl::new(
            Arc::clone(&session),
            planes,
            req.cfg.clone(),
        ));
        *self.live.lock().unwrap_or_else(|e| e.into_inner()) = Some(Live {
            session,
            planes: Arc::clone(&processes),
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
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(live) = live {
            live.planes.lock().await.kill_all().await;
        }
        Ok(())
    }

    async fn plane_stats(&self) -> PlaneStats {
        let planes = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| Arc::clone(&l.planes));
        let Some(planes) = planes else {
            return PlaneStats::default();
        };
        let p = planes.lock().await;
        PlaneStats {
            data_tx_bytes: Some(p.data_stats().totals().bytes_injected),
            ..PlaneStats::default()
        }
    }

    async fn shut_down(&self) -> Result<(), RadioError> {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(live) = live {
            live.planes.lock().await.kill_all().await;
            let _ = live
                .session
                .client
                .request(ados_radio_wire::Msg::CloseAdapter {
                    id: live.session.adapter.id,
                })
                .await;
        }
        Ok(())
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
