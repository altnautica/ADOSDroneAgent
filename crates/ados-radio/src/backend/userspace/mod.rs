//! Userspace USB radio backend: the RTL8812EU is driven by the radio driver
//! daemon over its local socket, and the data planes run on the in-process
//! link engine (see [`planes`]).

pub mod air_relay;
pub mod backend;
pub mod client;
pub mod control;
pub mod phy;
pub mod plane_proc;
pub mod planes;
mod rxlink;
pub mod survey;

use std::sync::atomic::{AtomicBool, AtomicI16, AtomicU8, Ordering};
use std::sync::Arc;

use ados_radio_wire::{
    AdapterInfo, AdapterState, Caps, CcaMode, FwKind, Msg, RegMode, RxMsg, StatsMsg, RX_MATCH_LEN,
};
use ados_wfb_engine::RateSel;
use tokio::sync::mpsc;

use ados_link_model::config::{link_id, WfbConfig, CONTROL_MCS, SLOT_GROUND};
use client::{AdapterEvent, ClientError, RadiodClient};
use planes::{RxPlane, TxPlane};

/// USB ids of the only adapter the daemon drives.
pub const RTL8812EU_VID: u16 = 0x0bda;
pub const RTL8812EU_PID: u16 = 0xa81a;
/// `video.wfb.adapter` value that takes the first free adapter.
pub const ADAPTER_AUTO: &str = "auto";
/// Name this backend gives itself in `Hello`.
pub const CLIENT_NAME: &str = "ados-radio";

/// The drone's planes on the frozen UDP ports: data (port 0, 5600), control
/// transmit (port 1, 5803) and the uplink control receiver (port 1, 5810).
/// Aux planes open on demand with [`aux_planes`].
pub fn drone_planes(cfg: &WfbConfig) -> (Vec<TxPlane>, Vec<RxPlane>) {
    let own = link_id(cfg.fleet_id, cfg.fleet_slot);
    let uplink = link_id(cfg.fleet_id, SLOT_GROUND);
    (
        vec![
            TxPlane {
                name: "data",
                radio_port: 0,
                link_id: own,
                udp_in: 5600,
                fec_k: cfg.fec_k,
                fec_n: cfg.fec_n,
                fec_timeout_ms: 0,
                mcs: cfg.mcs_index,
            },
            TxPlane {
                name: "control",
                radio_port: 1,
                link_id: own,
                udp_in: 5803,
                fec_k: 1,
                fec_n: 2,
                fec_timeout_ms: 0,
                mcs: CONTROL_MCS,
            },
        ],
        vec![RxPlane {
            name: "control",
            radio_port: 1,
            link_id: uplink,
            udp_out: 5810,
        }],
    )
}

/// The aux application-stream pair (transmit port 2, receive port 3).
pub fn aux_planes(cfg: &WfbConfig) -> (TxPlane, RxPlane) {
    (
        TxPlane {
            name: "aux",
            radio_port: 2,
            link_id: link_id(cfg.fleet_id, cfg.fleet_slot),
            udp_in: cfg.aux_tx_port,
            fec_k: cfg.aux_fec_k,
            fec_n: cfg.aux_fec_n,
            fec_timeout_ms: 0,
            mcs: cfg.aux_mcs(),
        },
        RxPlane {
            name: "aux",
            radio_port: 3,
            link_id: link_id(cfg.fleet_id, SLOT_GROUND),
            udp_out: cfg.aux_rx_port,
        },
    )
}

/// What every plane's modulation starts from: HT, the base width
/// ([`base_width`]), the kernel path's defaults for every other knob. Each plane
/// brings its own MCS ([`TxPlane::mcs`]).
pub fn base_rate(cfg: &WfbConfig) -> RateSel {
    RateSel {
        mcs: CONTROL_MCS,
        width_mhz: base_width(cfg),
        sgi: false,
        ldpc: false,
        stbc: false,
        vht: false,
    }
}

/// The width the control and aux planes run, and the data plane until a peer
/// agrees on more: the configured narrowband width, else 20 MHz.
pub fn base_width(cfg: &WfbConfig) -> u8 {
    let w = cfg.data_width_mhz();
    if phy::is_narrowband(w) {
        w
    } else {
        ados_link_model::hop::caps::BASELINE_WIDTH_MHZ
    }
}

/// The installed `ados-wfb-plane` binary, under the host's binaries
/// directory.
pub fn plane_bin() -> std::path::PathBuf {
    ados_protocol::paths::bin_dir().join(format!("ados-wfb-plane{}", std::env::consts::EXE_SUFFIX))
}

/// The USB paths the agent config reserves outside the link (see
/// [`pick_adapter`]).
pub fn reserved_paths() -> Vec<String> {
    ados_link_model::config::RadioAdaptersConfig::load_from(&ados_protocol::paths::config_path())
        .reserved_paths()
}

/// Choose the adapter: an exact `bus_path` match, or for [`ADAPTER_AUTO`] the
/// first free supported adapter not in `reserved` (the paths `radio.adapters`
/// gives a role outside the link: survey, idle, mesh).
pub fn pick_adapter<'a>(
    list: &'a [AdapterInfo],
    want: &str,
    reserved: &[String],
) -> Option<&'a AdapterInfo> {
    let supported = |a: &&AdapterInfo| a.vid == RTL8812EU_VID && a.pid == RTL8812EU_PID;
    if want == ADAPTER_AUTO {
        list.iter()
            .filter(supported)
            .filter(|a| !reserved.contains(&a.bus_path))
            .find(|a| a.state == AdapterState::Free)
    } else {
        list.iter().filter(supported).find(|a| a.bus_path == want)
    }
}

/// An adapter opened for transmit and receive through the daemon.
pub struct Session {
    pub client: Arc<RadiodClient>,
    pub adapter: AdapterInfo,
    pub caps: Caps,
    events: Option<mpsc::Receiver<AdapterEvent>>,
    rx: Option<mpsc::Receiver<RxMsg>>,
    /// The channel the daemon last confirmed landing on; 0 until one did.
    channel: AtomicU8,
    /// The width the daemon last confirmed landing at, MHz.
    width: AtomicU8,
    /// The TX power the daemon last read back, qdBm; `i16::MIN` until read.
    readback_qdbm: AtomicI16,
    /// The adapter was unplugged or its firmware stopped answering.
    lost: AtomicBool,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("no RTL8812EU adapter matches {0:?}")]
    NoAdapter(String),
    #[error("radio driver answered {0:#04x} unexpectedly")]
    Unexpected(u8),
    #[error("channel {number} has no {width_mhz} MHz tuning")]
    NoWidth { number: u8, width_mhz: u8 },
}

fn expect_ok(m: Msg) -> Result<(), SessionError> {
    match m {
        Msg::Ok { .. } => Ok(()),
        other => Err(SessionError::Unexpected(other.type_byte())),
    }
}

impl Session {
    /// Connect to `socket`, open the adapter `want` selects, apply the
    /// regulatory posture and subscribe to every received frame.
    pub async fn open(
        socket: &str,
        want: &str,
        regulatory: Option<[u8; 2]>,
        fw: FwKind,
    ) -> Result<Self, SessionError> {
        let (client, pushes) = RadiodClient::connect(socket, CLIENT_NAME).await?;
        Self::open_on(client, pushes, want, &reserved_paths(), regulatory, fw).await
    }

    /// [`Session::open`] over an existing connection.
    pub async fn open_on(
        client: RadiodClient,
        pushes: client::Pushes,
        want: &str,
        reserved: &[String],
        regulatory: Option<[u8; 2]>,
        fw: FwKind,
    ) -> Result<Self, SessionError> {
        let list = match client.request(Msg::ListAdapters).await? {
            Msg::AdapterList(l) => l,
            other => return Err(SessionError::Unexpected(other.type_byte())),
        };
        let adapter = pick_adapter(&list, want, reserved)
            .cloned()
            .ok_or_else(|| SessionError::NoAdapter(want.to_owned()))?;
        let caps = match client
            .request(Msg::OpenAdapter {
                id: adapter.id,
                fw,
                rx: true,
                tx: true,
            })
            .await?
        {
            Msg::OpenAck { caps, .. } => caps,
            other => return Err(SessionError::Unexpected(other.type_byte())),
        };
        let (mode, country) = match regulatory {
            Some(c) => (RegMode::Pinned, c),
            None => (RegMode::Unrestricted, *b"00"),
        };
        expect_ok(
            client
                .request(Msg::SetRegulatory {
                    id: adapter.id,
                    mode,
                    country,
                })
                .await?,
        )?;
        expect_ok(
            client
                .request(Msg::SubscribeRx {
                    id: adapter.id,
                    mask: [0; RX_MATCH_LEN],
                    value: [0; RX_MATCH_LEN],
                })
                .await?,
        )?;
        Ok(Self {
            client: Arc::new(client),
            adapter,
            caps,
            events: Some(pushes.events),
            rx: Some(pushes.rx),
            channel: AtomicU8::new(0),
            width: AtomicU8::new(0),
            readback_qdbm: AtomicI16::new(i16::MIN),
            lost: AtomicBool::new(false),
        })
    }

    /// The receive stream, once (the planes own it).
    pub fn take_rx(&mut self) -> Option<mpsc::Receiver<RxMsg>> {
        self.rx.take()
    }

    /// The adapter event stream, once.
    pub fn take_events(&mut self) -> Option<mpsc::Receiver<AdapterEvent>> {
        self.events.take()
    }

    /// Fold one adapter event: a [`plane_proc::lost`] kind on this session's
    /// adapter loses it. Returns whether it did. Events of other adapters the
    /// daemon holds are not this session's.
    pub fn note_event(&self, ev: &AdapterEvent) -> bool {
        if ev.id != self.adapter.id {
            return false;
        }
        let lost = plane_proc::lost(ev.kind);
        tracing::warn!(kind = ?ev.kind, detail = ev.detail, lost, "radio.userspace.adapter_event");
        if lost {
            self.lost.store(true, Ordering::Relaxed);
        }
        lost
    }

    /// The adapter is gone for this session; a fresh bring-up must reopen it.
    pub fn adapter_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    pub async fn set_channel(
        &self,
        number: u8,
        width_mhz: u8,
        fast: bool,
    ) -> Result<(), SessionError> {
        expect_ok(
            self.client
                .request(Msg::SetChannel {
                    id: self.adapter.id,
                    number,
                    width_mhz,
                    sec: phy::sec_offset(number, width_mhz)
                        .ok_or(SessionError::NoWidth { number, width_mhz })?,
                    fast,
                })
                .await?,
        )?;
        // The daemon acknowledges only after the synthesizer locked.
        self.channel.store(number, Ordering::Relaxed);
        self.width.store(width_mhz, Ordering::Relaxed);
        Ok(())
    }

    /// The width the daemon last confirmed, MHz; `None` until a tune landed.
    pub fn width(&self) -> Option<u8> {
        Some(self.width.load(Ordering::Relaxed)).filter(|&w| w != 0)
    }

    /// The channel the daemon last confirmed.
    pub fn channel(&self) -> Option<u8> {
        Some(self.channel.load(Ordering::Relaxed)).filter(|&c| c != 0)
    }

    /// The TX power the daemon last read back from the chip, qdBm.
    pub fn readback_qdbm(&self) -> Option<i16> {
        Some(self.readback_qdbm.load(Ordering::Relaxed)).filter(|&q| q != i16::MIN)
    }

    /// Returns `(applied, read back)` in qdBm.
    pub async fn set_tx_power(&self, qdbm: i16) -> Result<(i16, i16), SessionError> {
        match self
            .client
            .request(Msg::SetTxPower {
                id: self.adapter.id,
                qdbm,
            })
            .await?
        {
            Msg::TxPowerAck {
                applied_qdbm,
                readback_qdbm,
                ..
            } => {
                self.readback_qdbm.store(readback_qdbm, Ordering::Relaxed);
                Ok((applied_qdbm, readback_qdbm))
            }
            other => Err(SessionError::Unexpected(other.type_byte())),
        }
    }

    pub async fn set_cca(&self, disabled: bool) -> Result<(), SessionError> {
        let mode = if disabled {
            CcaMode::Disabled
        } else {
            CcaMode::Normal
        };
        expect_ok(
            self.client
                .request(Msg::SetCca {
                    id: self.adapter.id,
                    mode,
                })
                .await?,
        )
    }

    pub async fn stats(&self) -> Result<StatsMsg, SessionError> {
        match self
            .client
            .request(Msg::GetStats {
                id: self.adapter.id,
            })
            .await?
        {
            Msg::Stats(s) => Ok(s),
            other => Err(SessionError::Unexpected(other.type_byte())),
        }
    }
}

#[cfg(test)]
mod tests;
