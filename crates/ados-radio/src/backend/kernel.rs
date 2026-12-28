//! The kernel monitor-mode backend: `iw` drives the interface, the wfb-ng
//! binaries produce the planes as process groups ([`RadioProcesses`]), and a
//! live data-plane retune goes to the transmitter's management socket through
//! the process group it owns.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Mutex as AsyncMutex;

use crate::adapter;
use crate::cmdsock::TxPowerState;
use crate::daemon::bringup::phy::{ensure_monitor_and_channel, ensure_radiating, set_channel};
use crate::process::{plane_handle, PlaneHandle, RadioProcesses, TxPlaneCounters};
use crate::reg_gate::Posture;
use ados_link_model::config::WfbConfig;
use ados_link_model::keys::wfb_tx_key;
use ados_link_model::link_quality::LinkStats;

use super::{
    BackendAvailability, BackendKind, BringUp, Detection, LivePlanes, PlaneStats, RadioBackend,
    RadioError, RadioInfo, Selected,
};

/// The radio one successful bring-up left running.
struct Live {
    iface: String,
    processes: PlaneHandle,
    data_stats: Arc<TxPlaneCounters>,
    link: Arc<AsyncMutex<LinkStats>>,
    usb_speed_mbps: Option<u32>,
}

/// Linux monitor mode plus the wfb-ng binaries.
pub struct KernelMonitorBackend {
    /// The service config. A whole-group restart rebuilds the control planes
    /// from it and the data plane from the retained trio over it.
    cfg: WfbConfig,
    /// Held only to clone handles out, never across an await.
    live: Mutex<Option<Live>>,
}

impl KernelMonitorBackend {
    pub fn new(cfg: WfbConfig) -> Self {
        Self {
            cfg,
            live: Mutex::new(None),
        }
    }

    /// The live radio. A panic elsewhere while the lock was held leaves the
    /// handles valid, so a poisoned lock is still served.
    fn live(&self) -> MutexGuard<'_, Option<Live>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn iface(&self) -> Result<String, RadioError> {
        self.live()
            .as_ref()
            .map(|l| l.iface.clone())
            .ok_or(RadioError::NotUp)
    }
}

/// The kernel backend's probe: a Linux host with the wireless interface
/// present (the pinned one, or any when none is pinned). Reads `/sys` only.
pub fn probe_kernel_monitor(cfg: &WfbConfig) -> BackendAvailability {
    if !cfg!(target_os = "linux") {
        return BackendAvailability::Impossible("kernel monitor mode needs a Linux host");
    }
    let net = Path::new("/sys/class/net");
    let present = if cfg.interface.is_empty() {
        std::fs::read_dir(net)
            .map(|dir| {
                dir.flatten()
                    .any(|entry| entry.path().join("phy80211").exists())
            })
            .unwrap_or(false)
    } else {
        net.join(&cfg.interface).join("phy80211").exists()
    };
    if present {
        BackendAvailability::Ready
    } else {
        BackendAvailability::Unavailable("no wireless interface present")
    }
}

/// Keep the GLOBAL regulatory domain sane right after the monitor-mode churn.
///
/// A self-managed injection PHY (the RTL family) can leave its EEPROM-baked
/// country as the global domain after that churn. A normal onboard FullMAC
/// adapter then obeys that domain and can keep its association yet lose its
/// data path (the management-WiFi break with no failover). Re-asserting the
/// wanted domain now means the baked country never lingers as the effective
/// global. Under the unrestricted posture this still re-asserts the configured
/// fallback domain (never `00`). SAFETY: a domain is forced only when it
/// permits the rendezvous channel, the same gate the bring-up passed, so this
/// can never cap the radio. The reactive WiFi self-heal in the supervisor
/// stays as the backstop.
async fn reassert_reg_domain(iface: &str, req: &BringUp<'_>) {
    use crate::adapter::ReassertOutcome;
    use crate::reg_reassert::{reg_reassert_detail, REG_REASSERT_KIND, REG_REASSERT_SEVERITY};
    let wanted = req.region.wanted_domain.as_str();
    match adapter::reconcile_reg_domain(wanted, req.rendezvous, req.rendezvous_permitted).await {
        ReassertOutcome::Reasserted { from, to, .. } => {
            req.events.emit(
                REG_REASSERT_KIND,
                REG_REASSERT_SEVERITY,
                reg_reassert_detail(iface, from.as_deref(), &to, req.rendezvous, true),
            );
        }
        // In-sync / no-wanted / channel-unsafe: no durable event. The skip path
        // already logged a warning inside reconcile_reg_domain.
        ReassertOutcome::InSync
        | ReassertOutcome::NoWanted
        | ReassertOutcome::SkippedChannelUnsafe => {}
    }
}

#[async_trait::async_trait]
impl RadioBackend for KernelMonitorBackend {
    type Planes = LivePlanes;

    fn kind(&self) -> BackendKind {
        BackendKind::KernelMonitor
    }

    fn probe(cfg: &WfbConfig) -> BackendAvailability {
        probe_kernel_monitor(cfg)
    }

    async fn bring_up(&self, req: BringUp<'_>) -> Result<LivePlanes, RadioError> {
        let iface = req.adapter.ifname.as_str();
        let channel = req.channel;
        // Re-assert monitor mode and land on the channel first. A self-managed
        // injection PHY (the RTL family), or a concurrent regulatory-domain set
        // on the same wiphy, can revert the vif to managed between adapter
        // selection and here; a managed interface rejects `iw set channel` with
        // EBUSY. Spawning wfb_tx on a managed / mis-tuned interface advances
        // tx_bytes while radiating nothing a ground station can decode, so the
        // channel must land, verified, before TX starts.
        if !ensure_monitor_and_channel(iface, channel).await {
            tracing::error!(
                iface,
                channel,
                note =
                    "monitor mode + channel never landed (EBUSY); not starting TX, retrying bring-up",
                "wfb_channel_set_unrecovered"
            );
            return Err(RadioError::ChannelNotLanded { channel });
        }

        reassert_reg_domain(iface, &req).await;

        // Clamp TX power BEFORE wfb_tx starts injecting. Critical on host-VBUS
        // rigs: the driver default (~17-20 dBm) browns out the adapter. Ramps up
        // from the configured floor on rejection, never past the configured
        // ceiling. The power-budget clamp is NEVER lifted by the unrestricted
        // posture; only the muted-readback handling differs (surface vs abort,
        // see set_tx_power_modal).
        let tx_dbm = match ensure_radiating(
            iface,
            channel,
            req.tx_power.requested(),
            req.tx_power.max_dbm(),
            req.region.is_unrestricted(),
        )
        .await
        {
            Some(dbm) => {
                req.tx_power.record_applied(Some(dbm));
                dbm
            }
            None => {
                // No in-budget TX power was accepted, or the PHY stayed pinned
                // at the muted not-permitted floor through every recovery
                // attempt. Starting wfb_tx now either injects into a dead PHY
                // (every sendmsg returns ENOBUFS) or radiates at the driver
                // default.
                tracing::error!(
                    iface,
                    channel,
                    note = "TX power not applied in budget or PHY muted after recovery; not starting TX, retrying bring-up",
                    "wfb_phy_muted_unrecovered"
                );
                return Err(RadioError::NotRadiating { channel });
            }
        };

        // The data wfb_tx, the tx/rx control planes and the stats reader, each
        // in its own session. The control plane carries HopAnnounce/HopAck over
        // the air, so it MUST run for FHSS.
        let processes = match RadioProcesses::spawn(
            iface,
            req.cfg,
            &wfb_tx_key(),
            req.link.clone(),
            req.video_queue,
        )
        .await
        {
            Ok(p) => plane_handle(p),
            Err(e) => {
                tracing::warn!(error = %e, "wfb_spawn_failed");
                return Err(RadioError::PlanesNotStarted(e));
            }
        };
        let data_stats = processes.lock().await.data_stats();
        *self.live() = Some(Live {
            iface: iface.to_string(),
            processes: processes.clone(),
            data_stats,
            link: req.link,
            usb_speed_mbps: req.adapter.usb_speed_mbps,
        });
        Ok(LivePlanes { processes, tx_dbm })
    }

    /// `iw set channel`, verified. The regulatory domain is global on this
    /// backend and set at bring-up; a retune does not change it.
    async fn retune(&self, channel: u8, _region: &Posture) -> Result<(), RadioError> {
        let iface = self.iface()?;
        if set_channel(&iface, channel).await {
            Ok(())
        } else {
            Err(RadioError::ChannelNotLanded { channel })
        }
    }

    /// The down -> monitor -> up -> channel cycle and the TX power set, with
    /// both readbacks verified, while the wfb planes keep running: respawning a
    /// process can never un-mute a driver/PHY-level mute.
    async fn restore_radiating(
        &self,
        channel: u8,
        region: &Posture,
        tx_power: &TxPowerState,
    ) -> Result<i8, RadioError> {
        let iface = self.iface()?;
        let dbm = ensure_radiating(
            &iface,
            channel,
            tx_power.requested(),
            tx_power.max_dbm(),
            region.is_unrestricted(),
        )
        .await
        .ok_or(RadioError::NotRadiating { channel })?;
        tx_power.record_applied(Some(dbm));
        Ok(dbm)
    }

    /// Kill and respawn the whole process group. The data plane comes back on
    /// the retained trio, so a hop never reverts a pinned tier.
    async fn restart_planes(&self) -> Result<(), RadioError> {
        let (processes, link) = {
            let live = self.live();
            let live = live.as_ref().ok_or(RadioError::NotUp)?;
            (live.processes.clone(), live.link.clone())
        };
        let mut p = processes.lock().await;
        if p.respawn_group(&self.cfg, link).await {
            Ok(())
        } else {
            Err(RadioError::PlanesNotRestarted)
        }
    }

    async fn stop_planes(&self) -> Result<(), RadioError> {
        let live = self.live().take();
        if let Some(live) = live {
            live.processes.lock().await.kill_all().await;
        }
        Ok(())
    }

    /// The data plane's injected bytes come from the transmitter's own stats
    /// totals, and the last valid receive from the uplink block the control
    /// receivers feed. The drone runs no video receiver.
    async fn plane_stats(&self) -> PlaneStats {
        let handles = self
            .live()
            .as_ref()
            .map(|l| (l.data_stats.clone(), l.link.clone(), l.usb_speed_mbps));
        let Some((data_stats, link, usb_speed_mbps)) = handles else {
            return PlaneStats::default();
        };
        let last_valid_rx = link.lock().await.measured_at;
        PlaneStats {
            data_tx_bytes: Some(data_stats.totals().bytes_injected),
            last_valid_rx,
            adapter_usb_mbps: usb_speed_mbps,
            ..PlaneStats::default()
        }
    }

    /// Kill the process group, then put the adapter back in managed mode so it
    /// is not left stuck in monitor.
    async fn shut_down(&self) -> Result<(), RadioError> {
        let live = self.live().take();
        if let Some(live) = live {
            live.processes.lock().await.kill_all().await;
            adapter::set_managed_mode(&live.iface).await;
        }
        Ok(())
    }

    /// Scan every adapter, resolve the configured roles, and read the
    /// selected adapter's enabled and DFS channel sets from its PHY.
    async fn detect(&self, cfg: &WfbConfig) -> Detection {
        let outcome = adapter::detect_all(&cfg.interface, &[]).await;
        let roles_cfg = ados_link_model::config::RadioAdaptersConfig::load_from(
            &ados_protocol::paths::config_path(),
        );
        let plan = adapter::AdapterPlan::new(adapter::resolve_roles(
            &outcome.verified(),
            &roles_cfg,
            false,
        ));
        let selected = match plan.map(|p| p.tx().adapter.clone()) {
            Some(adapter) => Some(Selected {
                enabled: adapter::enabled_channels(&adapter.ifname).await,
                dfs: adapter::dfs_channels(&adapter.ifname).await,
                adapter,
            }),
            None => None,
        };
        Detection {
            compatible: outcome.compatible_monitor(),
            scanned: outcome.scanned,
            selected,
        }
    }

    /// One `iw dev <if> info`: the live channel and the TX-power readback.
    async fn read_info(&self) -> RadioInfo {
        let Ok(iface) = self.iface() else {
            return RadioInfo::default();
        };
        let info = adapter::read_iface_info(&iface).await;
        RadioInfo {
            channel: info.and_then(|i| i.channel),
            txpower_dbm: info.and_then(|i| i.txpower_dbm),
            ..RadioInfo::default()
        }
    }

    /// `iw <if> scan`, ranked by access-point count.
    async fn scan_channels(&self) -> Vec<(u8, u32)> {
        match self.iface() {
            Ok(iface) => crate::channel::scan_channels(&iface).await,
            Err(_) => crate::channel::unranked_channels(),
        }
    }

    /// A scan can drop the interface out of monitor mode; put it back.
    async fn restore_after_scan(&self, channel: u8) {
        if let Ok(iface) = self.iface() {
            adapter::restore_monitor_if_needed(&iface, channel).await;
        }
    }

    /// The kernel path never sends RadioCaps.
    async fn local_caps(&self) -> Option<ados_link_model::hop::caps::LocalCaps> {
        None
    }

    /// The kernel path runs the 20 MHz baseline its interface was set to.
    async fn apply_link_phy(&self, _phy: ados_link_model::hop::caps::LinkPhy) -> bool {
        false
    }
}
