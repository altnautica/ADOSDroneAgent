//! The controller connection to the radio driver daemon: opens adapters by USB
//! path, applies their settings and tunes them.
//!
//! The daemon's adapter ids do not outlive a long unplug or a daemon restart.
//! A request that finds its id or the connection gone opens the adapter again
//! by USB path, re-applies its settings and is sent once more.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

use ados_radio::backend::userspace::client::{ClientError, Pushes, RadiodClient};
use ados_radio::backend::userspace::phy::{fw_for_width, land_width, sec_offset};
use ados_radio_wire::{Caps, ErrorCode, EventKind, Msg, RegMode};
use tokio::sync::Mutex;

use super::IfaceBringUp;

const CLIENT: &str = "ados-groundlink";
/// Refusals that say the id we hold no longer names an open adapter.
const STALE_ID: [u16; 3] = [
    ErrorCode::NoSuchAdapter as u16,
    ErrorCode::UsbIo as u16,
    // Also the daemon's answer for an adapter that is not open.
    ErrorCode::BadRequest as u16,
];

/// The controller connection and the adapters it holds, by USB path.
pub(super) struct Ctl {
    pub(super) client: RadiodClient,
    pushes: Pushes,
    /// Adapters opened with their region applied.
    pub(super) ids: HashMap<String, u32>,
}

impl Ctl {
    /// Forget every held adapter the daemon reported gone or faulted.
    fn drain_events(&mut self) {
        while let Ok(ev) = self.pushes.events.try_recv() {
            if matches!(ev.kind, EventKind::Unplugged | EventKind::FwFault) {
                self.ids.retain(|_, id| *id != ev.id);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Link {
    pub(super) ctl: Option<Ctl>,
    /// The last bring-up asked for per adapter, applied whenever it is opened.
    pub(super) steps: HashMap<String, IfaceBringUp>,
}

/// What a failed request says about what the controller holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lost {
    Nothing,
    Adapter,
    Connection,
}

struct Fault {
    lost: Lost,
    why: String,
}

impl Fault {
    fn plain(why: String) -> Self {
        Self {
            lost: Lost::Nothing,
            why,
        }
    }

    fn context(self, what: &str) -> Self {
        Self {
            why: format!("{what}: {}", self.why),
            ..self
        }
    }
}

impl From<ClientError> for Fault {
    fn from(e: ClientError) -> Self {
        let lost = match &e {
            ClientError::Refused { code, .. } if STALE_ID.contains(code) => Lost::Adapter,
            ClientError::Closed | ClientError::Io(_) | ClientError::Wire(_) => Lost::Connection,
            _ => Lost::Nothing,
        };
        Self {
            lost,
            why: e.to_string(),
        }
    }
}

pub(super) struct Inner {
    socket: String,
    /// Locked for the length of an operation, so requests are serialised.
    pub(super) link: Mutex<Link>,
    /// The channel the daemon last confirmed per adapter.
    pub(super) channels: std::sync::Mutex<HashMap<String, u8>>,
    /// The caps the daemon reported for the first adapter opened.
    pub(super) caps: std::sync::Mutex<Option<Caps>>,
    /// The daemon's version, while connected.
    pub(super) version: std::sync::Mutex<Option<String>>,
    /// The data-plane width the adapters tune to where the channel has it,
    /// MHz; narrowband widths also pick the firmware at open.
    pub(super) width: AtomicU8,
}

pub(super) fn held<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    pub(super) fn new(socket: String, width_mhz: u8) -> Self {
        Self {
            socket,
            link: Mutex::default(),
            channels: std::sync::Mutex::default(),
            caps: std::sync::Mutex::default(),
            version: std::sync::Mutex::default(),
            width: AtomicU8::new(width_mhz),
        }
    }

    /// Apply `step` to `iface`: region, power, then its channel.
    pub(super) async fn bring_up(&self, iface: &str, step: IfaceBringUp) -> Result<(), String> {
        let mut link = self.link.lock().await;
        link.steps.insert(iface.to_owned(), step);
        if let Some(ctl) = &mut link.ctl {
            // Not held until the new settings are on.
            ctl.ids.remove(iface);
        }
        self.tune(&mut link, iface, step.channel, false).await
    }

    /// Tune `iface`, opening it again and trying once more when the daemon no
    /// longer knows the id or the connection is gone.
    pub(super) async fn tune(
        &self,
        link: &mut Link,
        iface: &str,
        channel: u8,
        fast: bool,
    ) -> Result<(), String> {
        let mut retried = false;
        loop {
            let Err(fault) = self.try_tune(link, iface, channel, fast).await else {
                held(&self.channels).insert(iface.to_owned(), channel);
                return Ok(());
            };
            match fault.lost {
                Lost::Nothing => return Err(fault.why),
                Lost::Adapter => {
                    if let Some(ctl) = &mut link.ctl {
                        ctl.ids.remove(iface);
                    }
                }
                Lost::Connection => self.disconnect(link),
            }
            if retried {
                return Err(fault.why);
            }
            retried = true;
            tracing::info!(interface = iface, error = %fault.why, "ground_userspace_adapter_reopening");
        }
    }

    async fn try_tune(
        &self,
        link: &mut Link,
        iface: &str,
        channel: u8,
        fast: bool,
    ) -> Result<(), Fault> {
        let (client, id, opened) = self.adapter(link, iface).await?;
        // A fast retune needs a tuned radio to start from.
        set_channel(client, id, channel, self.width(), fast && !opened).await
    }

    /// `iface`'s id on a live connection, and whether this call opened it.
    /// Opening applies the region and power last asked for.
    async fn adapter<'l>(
        &self,
        link: &'l mut Link,
        iface: &str,
    ) -> Result<(&'l RadiodClient, u32, bool), Fault> {
        let step = *link
            .steps
            .get(iface)
            .ok_or_else(|| Fault::plain(format!("{iface} was not brought up")))?;
        if link.ctl.as_ref().is_some_and(|c| c.client.is_closed()) {
            self.disconnect(link);
        }
        let ctl = match &mut link.ctl {
            Some(ctl) => ctl,
            none => none.insert(self.connect().await?),
        };
        ctl.drain_events();
        if let Some(&id) = ctl.ids.get(iface) {
            return Ok((&ctl.client, id, false));
        }
        let (id, caps) = open(&ctl.client, iface, step.transmit, self.width()).await?;
        held(&self.caps).get_or_insert(caps);
        // A refused region leaves the adapter open but not held: this
        // connection stays its controller, and the next request asks again.
        apply_settings(&ctl.client, iface, id, step).await?;
        ctl.ids.insert(iface.to_owned(), id);
        Ok((&ctl.client, id, true))
    }

    async fn connect(&self) -> Result<Ctl, Fault> {
        let (client, pushes) = RadiodClient::connect(&self.socket, CLIENT)
            .await
            .map_err(|e| Fault::plain(format!("radio driver: {e}")))?;
        *held(&self.version) = Some(client.daemon_version().to_owned());
        Ok(Ctl {
            client,
            pushes,
            ids: HashMap::new(),
        })
    }

    pub(super) fn disconnect(&self, link: &mut Link) {
        link.ctl = None;
        *held(&self.version) = None;
    }

    fn width(&self) -> u8 {
        self.width.load(Ordering::Relaxed)
    }
}

async fn open(
    client: &RadiodClient,
    iface: &str,
    transmit: bool,
    width_mhz: u8,
) -> Result<(u32, Caps), Fault> {
    let list = match client.request(Msg::ListAdapters).await? {
        Msg::AdapterList(l) => l,
        other => return Err(Fault::plain(format!("adapter list: {other:?}"))),
    };
    let id = list
        .iter()
        .find(|a| a.bus_path == iface)
        .map(|a| a.id)
        .ok_or_else(|| Fault::plain(format!("radio driver has no adapter at {iface}")))?;
    let open = Msg::OpenAdapter {
        id,
        fw: fw_for_width(width_mhz),
        rx: true,
        tx: transmit,
    };
    match client
        .request(open)
        .await
        .map_err(|e| Fault::from(e).context("open"))?
    {
        Msg::OpenAck { caps, .. } => Ok((id, caps)),
        other => Err(Fault::plain(format!("open {iface}: {other:?}"))),
    }
}

/// Region, then TX power on the transmit adapter. An adapter without its
/// region runs under the daemon's unrestricted default, so a refused region is
/// an error; a refused power is logged.
async fn apply_settings(
    client: &RadiodClient,
    iface: &str,
    id: u32,
    step: IfaceBringUp,
) -> Result<(), Fault> {
    let (mode, country) = match step.country {
        Some(c) => (RegMode::Pinned, c),
        None => (RegMode::Unrestricted, *b"00"),
    };
    expect_ok(client, Msg::SetRegulatory { id, mode, country })
        .await
        .map_err(|e| e.context("region"))?;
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
            tracing::warn!(interface = iface, requested = dbm, error = %e.why, "ground_wfb_txpower_not_applied");
        }
    }
    Ok(())
}

async fn expect_ok(client: &RadiodClient, msg: Msg) -> Result<(), Fault> {
    match client.request(msg).await? {
        Msg::Ok { .. } | Msg::TxPowerAck { .. } => Ok(()),
        other => Err(Fault::plain(format!("{other:?}"))),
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
) -> Result<(), Fault> {
    let width_mhz = land_width(channel, width_mhz);
    let sec = sec_offset(channel, width_mhz)
        .ok_or_else(|| Fault::plain(format!("channel {channel} at {width_mhz} MHz")))?;
    let msg = Msg::SetChannel {
        id,
        number: channel,
        width_mhz,
        sec,
        fast,
    };
    expect_ok(client, msg).await
}
