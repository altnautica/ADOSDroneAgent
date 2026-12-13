//! The receive plane's radio backend seam, the ground half of
//! [`ados_radio::backend`]: the same verbs, the same selection, the same plane
//! counters.
//!
//! [`KernelGroundBackend`] is the one implementation: Linux monitor mode on
//! every WFB adapter (the regulatory gate, monitor mode, TX power and the
//! rendezvous channel), the wfb-ng receivers and ground transmitters as process
//! groups spawned per fleet slot through the [`WfbRxManager`] it owns, and a
//! group channel setter that keeps every adapter on one channel. The acquirer
//! sweep and the hop follower retune through that setter
//! ([`KernelGroundBackend::channel_setter`]); [`GroundBackend::retune`] drives
//! it on the transmit adapter.
//!
//! The verbs return boxed futures, the crate's object-safe async form (see
//! [`ChannelSetter`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ados_radio::backend::{
    log_selection, probe_kernel_monitor, BackendAvailability, BackendKind, PlaneStats, RadioError,
};
use ados_radio::config::WfbConfig;
use ados_radio::link_quality::LinkStats;
use ados_radio::reg_gate::Posture;

use crate::acquire::ChannelSetter;

use super::seams::{GroupChannelSetter, IwChannelSetter, RadioGroup, SharedValidCounter};
use super::WfbRxManager;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The receive plane's radio backend.
pub trait GroundBackend: Send + Sync {
    /// Which backend this is.
    fn kind(&self) -> BackendKind;

    /// Whether this backend can drive an adapter on this host. Mutates nothing.
    fn probe(cfg: &WfbConfig) -> BackendAvailability
    where
        Self: Sized;

    /// Bring every resolved WFB adapter to receive-ready under the regulatory
    /// posture. A regulatory refusal is [`RadioError::Regulatory`].
    fn bring_up(&mut self) -> BoxFuture<'_, Result<(), RadioError>>;

    /// Move every adapter of the receive group to `channel`. The verdict is the
    /// transmit adapter's.
    fn retune<'a>(
        &'a self,
        channel: u8,
        region: &'a Posture,
    ) -> BoxFuture<'a, Result<(), RadioError>>;

    /// The live plane counters of the running generation.
    fn plane_stats(&self) -> BoxFuture<'_, PlaneStats>;

    /// Release every adapter. Idempotent.
    fn shut_down(&self) -> BoxFuture<'_, Result<(), RadioError>>;
}

/// The counters one receive generation feeds: the valid-decode counter the
/// stats reader advances and the link block it publishes.
#[derive(Clone)]
pub struct GroundPlanes {
    pub valid: SharedValidCounter,
    pub link: Arc<tokio::sync::Mutex<LinkStats>>,
}

/// Linux monitor mode plus the wfb-ng receive chain.
pub struct KernelGroundBackend {
    manager: WfbRxManager,
    /// Every WFB interface, transmit adapter first. Written at bring-up; the
    /// group setter, the hop follower and [`GroundBackend::shut_down`] read it.
    group: RadioGroup,
    setter: Arc<GroupChannelSetter>,
    /// Held only to clone handles out, never across an await.
    planes: Mutex<Option<GroundPlanes>>,
}

impl KernelGroundBackend {
    pub fn new(config: WfbConfig, group: RadioGroup) -> Self {
        Self {
            manager: WfbRxManager::new(config),
            setter: Arc::new(GroupChannelSetter::new(
                Arc::new(IwChannelSetter),
                group.clone(),
            )),
            group,
            planes: Mutex::new(None),
        }
    }

    /// The receive manager: the resolved adapters, the regulatory picture and
    /// the per-slot process spawns.
    pub fn manager(&self) -> &WfbRxManager {
        &self.manager
    }

    pub fn manager_mut(&mut self) -> &mut WfbRxManager {
        &mut self.manager
    }

    /// The channel setter every retune of this receive group goes through.
    pub fn channel_setter(&self) -> Arc<dyn ChannelSetter> {
        self.setter.clone()
    }

    /// Record the running generation's counters for [`GroundBackend::plane_stats`].
    pub fn attach_planes(&self, planes: GroundPlanes) {
        *self.planes.lock().unwrap() = Some(planes);
    }

    /// Forget the generation's counters once it is torn down.
    pub fn detach_planes(&self) {
        *self.planes.lock().unwrap() = None;
    }
}

/// The interfaces a shutdown restores: every WFB interface the receive loop
/// resolved, empty when it never resolved any.
pub(crate) async fn ifaces_to_restore(group: &RadioGroup) -> Vec<String> {
    group.lock().await.clone()
}

impl GroundBackend for KernelGroundBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::KernelMonitor
    }

    fn probe(cfg: &WfbConfig) -> BackendAvailability {
        probe_kernel_monitor(cfg)
    }

    /// Record every WFB interface in the group (so the group setter retunes all
    /// of them and the shutdown restores each), then run the interface
    /// bring-up: the regulatory gate, monitor mode, TX power and the
    /// rendezvous channel.
    fn bring_up(&mut self) -> BoxFuture<'_, Result<(), RadioError>> {
        Box::pin(async move {
            *self.group.lock().await = self.manager.radio_ifaces().to_vec();
            self.manager
                .prepare_interfaces()
                .await
                .map_err(RadioError::Regulatory)
        })
    }

    /// The regulatory domain is global on this backend and set at bring-up; a
    /// retune does not change it.
    fn retune<'a>(
        &'a self,
        channel: u8,
        _region: &'a Posture,
    ) -> BoxFuture<'a, Result<(), RadioError>> {
        Box::pin(async move {
            if self
                .setter
                .set_channel(self.manager.interface(), channel)
                .await
            {
                Ok(())
            } else {
                Err(RadioError::ChannelNotLanded { channel })
            }
        })
    }

    /// The primary slot's valid-decode count and the last decoded interval,
    /// from the counters the stats reader feeds. The receiver injects no video.
    fn plane_stats(&self) -> BoxFuture<'_, PlaneStats> {
        Box::pin(async move {
            let adapter_usb_mbps = self.manager.adapter().usb_speed_mbps;
            let planes = self.planes.lock().unwrap().clone();
            let Some(planes) = planes else {
                return PlaneStats {
                    adapter_usb_mbps,
                    ..PlaneStats::default()
                };
            };
            let last_valid_rx = planes.link.lock().await.measured_at;
            PlaneStats {
                data_rx_packets: u64::try_from(planes.valid.get()).ok(),
                last_valid_rx,
                adapter_usb_mbps,
                ..PlaneStats::default()
            }
        })
    }

    /// Restore every resolved WFB adapter to managed mode, the mirror of the
    /// drone-side teardown, so the kernel/NetworkManager can re-enumerate the
    /// RTLs instead of finding them stranded in monitor mode.
    fn shut_down(&self) -> BoxFuture<'_, Result<(), RadioError>> {
        Box::pin(async move {
            self.detach_planes();
            for iface in ifaces_to_restore(&self.group).await {
                tracing::info!(interface = %iface, "restoring receive adapter to managed mode");
                ados_radio::adapter::set_managed_mode(&iface).await;
            }
            Ok(())
        })
    }
}

/// The receive plane's backend for `cfg`, retuning the adapters in `group`.
pub fn select_ground_backend(cfg: &WfbConfig, group: RadioGroup) -> KernelGroundBackend {
    log_selection(cfg.backend, KernelGroundBackend::probe(cfg));
    KernelGroundBackend::new(cfg.clone(), group)
}
