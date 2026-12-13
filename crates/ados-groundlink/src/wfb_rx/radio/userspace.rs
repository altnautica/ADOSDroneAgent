//! The receive plane on the radio driver daemon. One controller connection
//! opens every adapter of the group (the transmit adapter for transmit, so
//! it controls the settings) and applies regulatory, power and channel; the
//! plane processes attach to the same adapters by USB path.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use ados_radio::backend::userspace::backend::{
    daemon_adapters, detected, radiod_socket, scanned_record,
};
use ados_radio::backend::userspace::client::{Pushes, RadiodClient};
use ados_radio::backend::userspace::phy::{fw_for_width, land_width, sec_offset};
use ados_radio::backend::userspace::{RTL8812EU_PID, RTL8812EU_VID};
use ados_radio::backend::BackendKind;
use ados_radio::config::RadioAdaptersConfig;
use ados_radio::hop::caps::LocalCaps;
use ados_radio_wire::{Caps, Msg, RegMode};
use tokio::sync::{Mutex, MutexGuard};

use super::{log_channel_set, BoxFuture, GroundRadio, IfaceBringUp, Program};
use crate::acquire::ChannelSetter;
use crate::adapter_plan::Resolution;

const CLIENT: &str = "ados-groundlink";
/// Installed beside the other service binaries.
static PLANE_BIN: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    ados_radio::backend::userspace::plane_bin()
        .to_string_lossy()
        .into_owned()
});

/// The controller connection and the adapters it holds, by USB path.
struct Ctl {
    client: RadiodClient,
    /// Kept so the connection's push channels stay open.
    _pushes: Pushes,
    ids: HashMap<String, u32>,
}

#[derive(Default)]
struct Inner {
    ctl: Mutex<Option<Ctl>>,
    /// The channel the daemon last confirmed per adapter.
    channels: std::sync::Mutex<HashMap<String, u8>>,
    /// The caps the daemon reported for the first adapter opened.
    caps: std::sync::Mutex<Option<Caps>>,
    /// The data-plane width the adapters tune to where the channel has it,
    /// MHz; narrowband widths also pick the firmware at open.
    width: AtomicU8,
}

/// The radio driver daemon backend of the receive plane.
#[derive(Clone)]
pub struct UserspaceRadio(Arc<Inner>);

impl UserspaceRadio {
    /// A radio whose adapters start at `base_width_mhz`: the configured
    /// narrowband width, else 20 MHz.
    pub fn new(base_width_mhz: u8) -> Self {
        let inner = Inner::default();
        inner.width.store(base_width_mhz, Ordering::Relaxed);
        Self(Arc::new(inner))
    }
}

impl Inner {
    /// The controller, connected (again) when there is no live connection,
    /// and `iface`'s id, opened when not held yet. The guard serialises the
    /// caller's requests.
    async fn lock_adapter(
        &self,
        iface: &str,
        transmit: bool,
    ) -> Result<(MutexGuard<'_, Option<Ctl>>, u32), String> {
        let mut guard = self.ctl.lock().await;
        if guard.as_ref().is_none_or(|c| c.client.is_closed()) {
            let (client, pushes) = RadiodClient::connect(&radiod_socket(), CLIENT)
                .await
                .map_err(|e| format!("radio driver: {e}"))?;
            *guard = Some(Ctl {
                client,
                _pushes: pushes,
                ids: HashMap::new(),
            });
        }
        let ctl = guard.as_mut().expect("connected above");
        let id = match ctl.ids.get(iface) {
            Some(&id) => id,
            None => {
                let (id, caps) = open(&ctl.client, iface, transmit, self.width()).await?;
                ctl.ids.insert(iface.to_owned(), id);
                self.caps
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert(caps);
                id
            }
        };
        Ok((guard, id))
    }

    fn width(&self) -> u8 {
        self.width.load(Ordering::Relaxed)
    }

    fn record_channel(&self, iface: &str, channel: u8) {
        let mut ch = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        ch.insert(iface.to_owned(), channel);
    }
}

async fn open(
    client: &RadiodClient,
    iface: &str,
    transmit: bool,
    width_mhz: u8,
) -> Result<(u32, Caps), String> {
    let list = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let id = list
        .iter()
        .find(|a| a.bus_path == iface)
        .map(|a| a.id)
        .ok_or_else(|| format!("radio driver has no adapter at {iface}"))?;
    let open = Msg::OpenAdapter {
        id,
        fw: fw_for_width(width_mhz),
        rx: true,
        tx: transmit,
    };
    match client.request(open).await {
        Ok(Msg::OpenAck { caps, .. }) => Ok((id, caps)),
        other => Err(format!("open {iface}: {other:?}")),
    }
}

async fn expect_ok(client: &RadiodClient, msg: Msg) -> Result<Msg, String> {
    match client.request(msg).await {
        Ok(m @ (Msg::Ok { .. } | Msg::TxPowerAck { .. })) => Ok(m),
        other => Err(format!("{other:?}")),
    }
}

/// Tune `id` to `channel` at `width_mhz` where the channel has that width,
/// else 20 MHz.
async fn set_channel(
    client: &RadiodClient,
    id: u32,
    channel: u8,
    width_mhz: u8,
    fast: bool,
) -> Result<(), String> {
    let width_mhz = land_width(channel, width_mhz);
    let sec = sec_offset(channel, width_mhz)
        .ok_or_else(|| format!("channel {channel} at {width_mhz} MHz"))?;
    let msg = Msg::SetChannel {
        id,
        number: channel,
        width_mhz,
        sec,
        fast,
    };
    expect_ok(client, msg).await.map(drop)
}

impl GroundRadio for UserspaceRadio {
    fn kind(&self) -> BackendKind {
        BackendKind::UserspaceUsb
    }

    /// Every RTL8812EU adapter the daemon lists is a candidate; the roles
    /// come from `radio.adapters` as on the kernel path. The pin names a
    /// kernel interface and does not apply.
    fn resolve<'a>(&'a self, _pin: &'a str, mesh: bool) -> BoxFuture<'a, Resolution> {
        Box::pin(async move {
            let list = daemon_adapters().await;
            let outcome = ados_radio::adapter::DetectionOutcome {
                scanned: list.iter().map(scanned_record).collect(),
                candidates: list
                    .iter()
                    .filter(|a| a.vid == RTL8812EU_VID && a.pid == RTL8812EU_PID)
                    .map(detected)
                    .collect(),
            };
            let cfg = RadioAdaptersConfig::load_from(&ados_protocol::paths::config_path());
            crate::adapter_plan::classify(&outcome, &cfg, mesh)
        })
    }

    /// The host's global regulatory domain: the daemon's adapters have no
    /// kernel PHY to ask.
    fn channel_sets<'a>(&'a self, _iface: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)> {
        Box::pin(ados_radio::adapter::global_channel_sets())
    }

    fn bring_up_iface<'a>(&'a self, iface: &'a str, step: IfaceBringUp) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let applied = bring_up(&self.0, iface, step).await;
            if let Err(e) = &applied {
                tracing::warn!(interface = iface, error = %e, "ground_wfb_userspace_bring_up_failed");
            } else {
                self.0.record_channel(iface, step.channel);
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
            let mut guard = self.0.ctl.lock().await;
            let Some(ctl) = guard.as_mut() else { return };
            if let Some(id) = ctl.ids.remove(iface) {
                tracing::info!(interface = %iface, "releasing receive adapter to the radio driver");
                let _ = ctl.client.request(Msg::CloseAdapter { id }).await;
            }
            if ctl.ids.is_empty() {
                *guard = None;
            }
        })
    }

    fn local_caps(&self) -> Option<LocalCaps> {
        let caps = (*self.0.caps.lock().unwrap_or_else(|e| e.into_inner()))?;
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
            let guard = self.0.ctl.lock().await;
            let Some(ctl) = guard.as_ref() else {
                return false;
            };
            let channels = self
                .0
                .channels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let mut ok = true;
            for (iface, &id) in &ctl.ids {
                let Some(&channel) = channels.get(iface) else {
                    continue;
                };
                if let Err(e) = set_channel(&ctl.client, id, channel, width_mhz, false).await {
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
            let r = match self.0.lock_adapter(interface, false).await {
                Ok((guard, id)) => {
                    set_channel(client(&guard), id, channel, self.0.width(), true).await
                }
                Err(e) => Err(e),
            };
            match r {
                Ok(()) => {
                    self.0.record_channel(interface, channel);
                    true
                }
                Err(e) => {
                    tracing::warn!(interface, channel, error = %e, "ground_userspace_retune_failed");
                    false
                }
            }
        })
    }

    fn live_channel<'a>(&'a self, interface: &'a str) -> BoxFuture<'a, Option<u8>> {
        let ch = self
            .0
            .channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(interface)
            .copied();
        Box::pin(async move { ch })
    }
}

fn client<'g>(guard: &'g MutexGuard<'_, Option<Ctl>>) -> &'g RadiodClient {
    &guard.as_ref().expect("held by lock_adapter").client
}

/// Regulatory, TX power (transmit adapter) and channel on one adapter.
/// Regulatory and power failures are logged; the channel decides.
async fn bring_up(inner: &Inner, iface: &str, step: IfaceBringUp) -> Result<(), String> {
    let (guard, id) = inner.lock_adapter(iface, step.transmit).await?;
    let client = client(&guard);
    let (mode, country) = match step.country {
        Some(c) => (RegMode::Pinned, c),
        None => (RegMode::Unrestricted, *b"00"),
    };
    if let Err(e) = expect_ok(client, Msg::SetRegulatory { id, mode, country }).await {
        tracing::warn!(interface = iface, error = %e, "ground_wfb_regulatory_not_applied");
    }
    if step.transmit {
        let dbm = if step.unrestricted {
            step.tx_power_dbm
        } else {
            step.tx_power_dbm.min(step.tx_power_max_dbm)
        };
        let power = Msg::SetTxPower {
            id,
            qdbm: i16::from(dbm) * 4,
        };
        if let Err(e) = expect_ok(client, power).await {
            tracing::warn!(interface = iface, requested = dbm, error = %e, "ground_wfb_txpower_not_applied");
        }
    }
    set_channel(client, id, step.channel, inner.width(), false).await
}
