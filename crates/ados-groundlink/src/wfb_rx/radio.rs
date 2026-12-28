//! What the receive plane asks of its radios, per backend: find the
//! adapters, bring each to receive-ready, retune and read the channel, the
//! programs that run the planes, and the release at shutdown.
//!
//! [`KernelRadio`] is Linux monitor mode through `iw` with the wfb-ng
//! binaries. [`UserspaceRadio`] is the radio driver daemon: one controller
//! connection holds every adapter open and owns its settings, and each plane
//! runs as an `ados-wfb-plane` process attached to the same adapters, so the
//! receive chain's process supervision is the same on both.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ados_radio::adapter::{DetectedAdapter, DetectionOutcome};
use ados_radio::backend::BackendKind;

use crate::acquire::ChannelSetter;

use super::seams::IwChannelSetter;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One plane program: the binary and the arguments that lead its options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Program {
    pub bin: &'static str,
    pub lead: &'static [&'static str],
}

/// How the receive plane reaches its radios.
pub trait GroundRadio: Send + Sync {
    fn kind(&self) -> BackendKind;

    /// Find the adapters and prove each one. `pin` is `video.wfb.interface`
    /// (kernel only). `in_use` are the adapters another radio group runs on:
    /// they are listed as they are and never touched.
    fn detect<'a>(
        &'a self,
        pin: &'a str,
        in_use: &'a [DetectedAdapter],
    ) -> BoxFuture<'a, DetectionOutcome>;

    /// The names ([`DetectedAdapter::ifname`]) of the adapters plugged in now,
    /// proven or not. Touches none of them.
    fn present(&self) -> BoxFuture<'_, Vec<String>>;

    /// `(enabled, dfs)` channel sets the regulatory gate judges for `iface`.
    fn channel_sets<'a>(&'a self, iface: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)>;

    /// Receive mode, TX power and `channel` on one adapter. Best-effort:
    /// each failed step is logged. `transmit` marks the transmit adapter.
    fn bring_up_iface<'a>(&'a self, iface: &'a str, step: IfaceBringUp) -> BoxFuture<'a, ()>;

    /// Every retune of the receive group goes through this setter.
    fn setter(&self) -> Arc<dyn ChannelSetter>;

    /// The receiver and transmitter programs.
    fn rx_program(&self) -> Program;
    fn tx_program(&self) -> Program;

    /// Hand `iface` back at shutdown.
    fn release<'a>(&'a self, iface: &'a str) -> BoxFuture<'a, ()>;

    /// The version of the driver daemon the radio is reached through; `None`
    /// on the kernel path and while not connected.
    fn driver_version(&self) -> Option<String> {
        None
    }

    /// The radio's capabilities for the RadioCaps this station advertises;
    /// `None` on a radio that does not advertise (the kernel path).
    fn local_caps(&self) -> Option<ados_link_model::hop::caps::LocalCaps> {
        None
    }

    /// Retune every held adapter to `width_mhz` on its channel (where the
    /// channel has that width), so the data plane the drone sends is received.
    /// Returns whether it was applied.
    fn set_data_width(&self, _width_mhz: u8) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

/// The per-adapter bring-up inputs.
#[derive(Debug, Clone, Copy)]
pub struct IfaceBringUp {
    pub transmit: bool,
    pub tx_power_dbm: i8,
    pub tx_power_max_dbm: i8,
    pub unrestricted: bool,
    pub channel: u8,
    /// The pinned country, `None` under the unrestricted posture.
    pub country: Option<[u8; 2]>,
}

/// Linux monitor mode and the wfb-ng binaries.
#[derive(Debug, Default)]
pub struct KernelRadio;

impl GroundRadio for KernelRadio {
    fn kind(&self) -> BackendKind {
        BackendKind::KernelMonitor
    }

    fn detect<'a>(
        &'a self,
        pin: &'a str,
        in_use: &'a [DetectedAdapter],
    ) -> BoxFuture<'a, DetectionOutcome> {
        Box::pin(ados_radio::adapter::detect_all(pin, in_use))
    }

    fn present(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(ados_radio::adapter::present_wfb_ifaces())
    }

    fn channel_sets<'a>(&'a self, iface: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)> {
        Box::pin(async move {
            (
                ados_radio::adapter::enabled_channels(iface).await,
                ados_radio::adapter::dfs_channels(iface).await,
            )
        })
    }

    fn bring_up_iface<'a>(&'a self, iface: &'a str, step: IfaceBringUp) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // Monitor mode: the 4× verify retry and the control-iface guard
            // live in the helper.
            if !ados_radio::adapter::set_monitor_mode_verified(iface, 4).await {
                tracing::warn!(interface = iface, "ground_wfb_monitor_not_verified");
            }
            // TX power before the receiver spawn, held inside the ceiling.
            if ados_radio::adapter::set_tx_power_modal(
                iface,
                step.tx_power_dbm,
                step.tx_power_max_dbm,
                step.unrestricted,
            )
            .await
            .is_none()
            {
                tracing::warn!(
                    interface = iface,
                    requested = step.tx_power_dbm,
                    max_dbm = step.tx_power_max_dbm,
                    "ground_wfb_txpower_not_applied"
                );
            }
            log_channel_set(
                iface,
                step.channel,
                IwChannelSetter.set_channel(iface, step.channel).await,
            );
        })
    }

    fn setter(&self) -> Arc<dyn ChannelSetter> {
        Arc::new(IwChannelSetter)
    }

    fn rx_program(&self) -> Program {
        Program {
            bin: "wfb_rx",
            lead: &[],
        }
    }

    fn tx_program(&self) -> Program {
        Program {
            bin: "wfb_tx",
            lead: &[],
        }
    }

    /// Back to managed mode, so the kernel and NetworkManager find the
    /// adapter usable instead of stranded in monitor mode.
    fn release<'a>(&'a self, iface: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            tracing::info!(interface = %iface, "restoring receive adapter to managed mode");
            ados_radio::adapter::set_managed_mode(iface).await;
        })
    }
}

pub(super) fn log_channel_set(iface: &str, channel: u8, ok: bool) {
    if ok {
        tracing::info!(interface = iface, channel, "ground_wfb_channel_set");
    } else {
        tracing::warn!(interface = iface, channel, "ground_wfb_channel_set_failed");
    }
}

#[cfg(feature = "userspace-usb")]
pub use userspace::UserspaceRadio;

#[cfg(feature = "userspace-usb")]
mod userspace;
