//! The receive plane on the radio driver daemon. Each radio group has its own
//! controller connection, so one that breaks takes no other group with it. It
//! opens every adapter of the group (the transmit adapter for transmit, so
//! it controls the settings) and applies regulatory, power and channel; the
//! plane processes attach to the same adapters by USB path.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use ados_link_model::hop::caps::LocalCaps;
use ados_radio::adapter::{DetectedAdapter, DetectionOutcome};
use ados_radio::backend::userspace::backend::{
    daemon_adapters, detected, radiod_socket, scanned_record,
};
use ados_radio::backend::userspace::{RTL8812EU_PID, RTL8812EU_VID};
use ados_radio::backend::BackendKind;
use ados_radio_wire::{AdapterInfo, Msg};

use super::{log_channel_set, BoxFuture, GroundRadio, IfaceBringUp, Program};
use crate::acquire::ChannelSetter;

mod controller;
use controller::{held, Inner};

/// Installed beside the other service binaries.
static PLANE_BIN: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    ados_radio::backend::userspace::plane_bin()
        .to_string_lossy()
        .into_owned()
});

/// The radio driver daemon backend of the receive plane.
#[derive(Clone)]
pub struct UserspaceRadio(Arc<Inner>);

impl UserspaceRadio {
    /// A radio whose adapters start at `base_width_mhz`: the configured
    /// narrowband width, else 20 MHz.
    pub fn new(base_width_mhz: u8) -> Self {
        Self::on_socket(radiod_socket(), base_width_mhz)
    }

    fn on_socket(socket: String, base_width_mhz: u8) -> Self {
        Self(Arc::new(Inner::new(socket, base_width_mhz)))
    }
}

/// The adapters of `list` that carry the link.
fn link_adapters(list: &[AdapterInfo]) -> impl Iterator<Item = &AdapterInfo> {
    list.iter()
        .filter(|a| a.vid == RTL8812EU_VID && a.pid == RTL8812EU_PID)
}

impl GroundRadio for UserspaceRadio {
    fn kind(&self) -> BackendKind {
        BackendKind::UserspaceUsb
    }

    /// Every RTL8812EU adapter the daemon lists is a candidate, whether or not
    /// a client holds it: looking opens nothing. The pin names a kernel
    /// interface and does not apply.
    fn detect<'a>(
        &'a self,
        _pin: &'a str,
        _in_use: &'a [DetectedAdapter],
    ) -> BoxFuture<'a, DetectionOutcome> {
        Box::pin(async move {
            let list = daemon_adapters().await;
            DetectionOutcome {
                scanned: list.iter().map(scanned_record).collect(),
                candidates: link_adapters(&list).map(detected).collect(),
            }
        })
    }

    fn present(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async {
            let list = daemon_adapters().await;
            link_adapters(&list).map(|a| a.bus_path.clone()).collect()
        })
    }

    /// The host's global regulatory domain: the daemon's adapters have no
    /// kernel PHY to ask.
    fn channel_sets<'a>(&'a self, _iface: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)> {
        Box::pin(ados_radio::adapter::global_channel_sets())
    }

    fn bring_up_iface<'a>(&'a self, iface: &'a str, step: IfaceBringUp) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let applied = self.0.bring_up(iface, step).await;
            if let Err(e) = &applied {
                tracing::warn!(interface = iface, error = %e, "ground_wfb_userspace_bring_up_failed");
            }
            log_channel_set(iface, step.channel, applied.is_ok());
        })
    }

    fn setter(&self) -> Arc<dyn ChannelSetter> {
        Arc::new(self.clone())
    }

    fn rx_program(&self) -> Program {
        Program {
            bin: PLANE_BIN.as_str(),
            lead: &["rx"],
        }
    }

    fn tx_program(&self) -> Program {
        Program {
            bin: PLANE_BIN.as_str(),
            lead: &["tx"],
        }
    }

    /// Close the adapter on the controller; the last close drops the
    /// connection.
    fn release<'a>(&'a self, iface: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut link = self.0.link.lock().await;
            link.steps.remove(iface);
            held(&self.0.channels).remove(iface);
            let Some(ctl) = &mut link.ctl else { return };
            if let Some(id) = ctl.ids.remove(iface) {
                tracing::info!(interface = %iface, "releasing receive adapter to the radio driver");
                let _ = ctl.client.request(Msg::CloseAdapter { id }).await;
            }
            if link.steps.is_empty() {
                self.0.disconnect(&mut link);
            }
        })
    }

    fn driver_version(&self) -> Option<String> {
        held(&self.0.version).clone()
    }

    fn local_caps(&self) -> Option<LocalCaps> {
        let caps = (*held(&self.0.caps))?;
        Some(LocalCaps {
            widths: caps.widths,
            ldpc: caps.ldpc,
            stbc: caps.stbc,
            max_nss: caps.max_nss,
            hop_us: caps.hop_us_typ,
        })
    }

    fn set_data_width(&self, width_mhz: u8) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            self.0.width.store(width_mhz, Ordering::Relaxed);
            let mut link = self.0.link.lock().await;
            let channels = held(&self.0.channels).clone();
            if channels.is_empty() {
                return false;
            }
            let mut ok = true;
            for (iface, channel) in channels {
                if let Err(e) = self.0.tune(&mut link, &iface, channel, false).await {
                    tracing::warn!(interface = %iface, channel, width_mhz, error = %e, "ground_userspace_width_not_applied");
                    ok = false;
                }
            }
            tracing::info!(width_mhz, ok, "ground_userspace_data_width");
            ok
        })
    }
}

impl ChannelSetter for UserspaceRadio {
    fn set_channel<'a>(&'a self, interface: &'a str, channel: u8) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let mut link = self.0.link.lock().await;
            match self.0.tune(&mut link, interface, channel, true).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(interface, channel, error = %e, "ground_userspace_retune_failed");
                    false
                }
            }
        })
    }

    fn live_channel<'a>(&'a self, interface: &'a str) -> BoxFuture<'a, Option<u8>> {
        let ch = held(&self.0.channels).get(interface).copied();
        Box::pin(async move { ch })
    }
}

#[cfg(all(test, unix))]
mod tests;
