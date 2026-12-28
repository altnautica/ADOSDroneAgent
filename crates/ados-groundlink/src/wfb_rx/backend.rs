//! The receive plane's radio backend seam, the ground half of
//! [`ados_radio::backend`]: the same verbs, the same selection, the same plane
//! counters.
//!
//! [`DirectGroundBackend`] drives every WFB adapter of the receive group (the
//! regulatory gate, receive mode, TX power and the rendezvous channel), the
//! receivers and ground transmitters as process groups spawned per fleet slot
//! through the [`WfbRxManager`] it owns, and a group channel setter that keeps
//! every adapter on one channel. Which radios it reaches, and how, is the
//! manager's [`GroundRadio`]: monitor mode with the wfb-ng binaries, or the
//! radio driver daemon with plane processes. The acquirer sweep and the hop
//! follower retune through the group setter
//! ([`DirectGroundBackend::channel_setter`]); [`GroundBackend::retune`]
//! drives it on the transmit adapter.
//!
//! The verbs return boxed futures, the crate's object-safe async form (see
//! [`ChannelSetter`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ados_link_model::config::WfbConfig;
use ados_radio::backend::{
    log_resolved, probe_kernel_monitor, resolve, BackendAvailability, BackendKind, PlaneStats,
    RadioError,
};
use ados_radio::reg_gate::Posture;

use crate::acquire::ChannelSetter;

use super::links::SlotLinks;
use super::radio::{GroundRadio, KernelRadio};
use super::seams::{GroupChannelSetter, RadioGroup, SharedValidCounter};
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
/// stats readers advance and the per-slot link blocks they record.
#[derive(Clone)]
pub struct GroundPlanes {
    pub valid: SharedValidCounter,
    pub links: SlotLinks,
}

/// The direct receive plane over its radio backend.
pub struct DirectGroundBackend {
    manager: WfbRxManager,
    /// Every WFB interface, transmit adapter first. Written at bring-up; the
    /// group setter, the hop follower and [`GroundBackend::shut_down`] read it.
    group: RadioGroup,
    setter: Arc<GroupChannelSetter>,
    /// Held only to clone handles out, never across an await.
    planes: Mutex<Option<GroundPlanes>>,
}

impl DirectGroundBackend {
    pub fn new(config: WfbConfig, group: RadioGroup, radio: Arc<dyn GroundRadio>) -> Self {
        Self {
            setter: Arc::new(GroupChannelSetter::new(radio.setter(), group.clone())),
            manager: WfbRxManager::with_radio(config, radio),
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

impl GroundBackend for DirectGroundBackend {
    fn kind(&self) -> BackendKind {
        self.manager.radio().kind()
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

    /// The valid-decode count of every video receiver and when the served slot
    /// last decoded, from the counters the stats readers feed. The receiver injects no video.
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
            let last_valid_rx = planes.links.served(std::time::Instant::now()).measured_at;
            PlaneStats {
                data_rx_packets: u64::try_from(planes.valid.get()).ok(),
                last_valid_rx,
                adapter_usb_mbps,
                ..PlaneStats::default()
            }
        })
    }

    /// Hand every resolved WFB adapter back, the mirror of the drone-side
    /// teardown: monitor-mode adapters return to managed mode so the kernel
    /// and NetworkManager can re-enumerate them; radio driver adapters are
    /// closed on the daemon.
    fn shut_down(&self) -> BoxFuture<'_, Result<(), RadioError>> {
        Box::pin(async move {
            self.detach_planes();
            for iface in ifaces_to_restore(&self.group).await {
                self.manager.radio().release(&iface).await;
            }
            Ok(())
        })
    }
}

/// The backend `cfg` selects, decided once for every radio group. `auto` takes
/// the radio driver when it offers a free adapter; `userspace` stays on it and
/// retries until it does.
pub fn select_ground_kind(cfg: &WfbConfig) -> BackendKind {
    #[cfg(feature = "userspace-usb")]
    let userspace = (cfg.backend != ados_config::radio_backend::BackendChoice::Kernel)
        .then(|| ados_radio::backend::userspace::backend::probe_userspace(cfg));
    #[cfg(not(feature = "userspace-usb"))]
    let userspace = None;
    let sel = resolve(
        cfg.backend,
        userspace,
        ados_radio::backend::select::KERNEL_HOST,
    );
    let chosen = match sel.kind {
        BackendKind::UserspaceUsb => userspace.unwrap_or(BackendAvailability::Ready),
        _ => probe_kernel_monitor(cfg),
    };
    log_resolved(cfg.backend, sel, chosen);
    sel.kind
}

/// One radio group's backend of `kind`, retuning the adapters in `group`. Each
/// has a radio of its own, so nothing one group does to its connection reaches
/// another.
pub fn ground_backend(
    cfg: &WfbConfig,
    kind: BackendKind,
    group: RadioGroup,
) -> DirectGroundBackend {
    let radio: Arc<dyn GroundRadio> = match kind {
        #[cfg(feature = "userspace-usb")]
        BackendKind::UserspaceUsb => Arc::new(super::radio::UserspaceRadio::new(
            ados_radio::backend::userspace::base_width(cfg),
        )),
        _ => Arc::new(KernelRadio),
    };
    DirectGroundBackend::new(cfg.clone(), group, radio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_config::radio_backend::BackendChoice;

    fn select(choice: BackendChoice) -> BackendKind {
        let cfg = WfbConfig {
            backend: choice,
            ..WfbConfig::default()
        };
        ground_backend(&cfg, select_ground_kind(&cfg), RadioGroup::default()).kind()
    }

    /// No radio driver daemon runs here: `auto` falls back to the kernel
    /// radios where they can run and waits on the daemon elsewhere;
    /// `userspace` always stays on the daemon and waits for it.
    #[test]
    fn selection_follows_the_choice_and_the_daemon() {
        assert_eq!(select(BackendChoice::Kernel), BackendKind::KernelMonitor);
        let auto = if ados_radio::backend::select::KERNEL_HOST {
            BackendKind::KernelMonitor
        } else {
            BackendKind::UserspaceUsb
        };
        assert_eq!(select(BackendChoice::Auto), auto);
        assert_eq!(select(BackendChoice::Userspace), BackendKind::UserspaceUsb);
    }
}
