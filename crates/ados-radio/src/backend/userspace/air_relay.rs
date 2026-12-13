//! The airborne relay (`video.wfb.role: relay`): the drone carries another
//! drone's link instead of its own. Frames of the upstream drone's link id
//! heard on the upstream adapter are re-injected unchanged (same link id and
//! ports, no FEC decode) on the downstream adapter, and the ground's uplink
//! the other way. With one adapter the relay repeats on the upstream channel.
//!
//! Each forwarded frame is remembered by a hash of its bytes, so a frame
//! heard twice (directly and through another relay) is sent once and two
//! relays never pass a frame back and forth.

use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::time::Duration;

use ados_radio_wire::{
    AdapterInfo, AdapterState, FwKind, Msg, SecOffset, RX_FLAG_CRC_OK, RX_MATCH_LEN,
};
use ados_wfb_engine::frame::channel_id_of;
use ados_wfb_engine::{OutFrame, RateSel};
use serde::Serialize;

use super::backend::radiod_socket;
use super::client::RadiodClient;
use super::planes::tx_msg;
use super::{pick_adapter, reserved_paths};
use crate::config::{link_id, RelayConfig, WfbConfig, SLOT_GROUND};
use crate::reg_gate::Posture;

/// Frames remembered for duplicate suppression.
const SEEN: usize = 4096;
/// How often the relay's sidecar is rewritten.
const PUBLISH_EVERY: Duration = Duration::from_secs(2);
/// Reconnect cadence after the daemon or an adapter goes away.
const RETRY: Duration = Duration::from_secs(3);

/// Receive subscription for every frame of `link_id`, on any port.
pub fn link_filter(link_id: u32) -> ([u8; RX_MATCH_LEN], [u8; RX_MATCH_LEN]) {
    let (mut mask, mut value) = ([0u8; RX_MATCH_LEN], [0u8; RX_MATCH_LEN]);
    mask[10..15].fill(0xff);
    value[10..12].copy_from_slice(b"WB");
    value[12..15].copy_from_slice(&(link_id & 0x00ff_ffff).to_be_bytes()[1..]);
    (mask, value)
}

/// Receive subscription for every wfb frame, whatever its link id.
pub fn wfb_filter() -> ([u8; RX_MATCH_LEN], [u8; RX_MATCH_LEN]) {
    let (mut mask, mut value) = ([0u8; RX_MATCH_LEN], [0u8; RX_MATCH_LEN]);
    mask[10..12].fill(0xff);
    value[10..12].copy_from_slice(b"WB");
    (mask, value)
}

/// The last [`SEEN`] frames, by a hash of their bytes.
#[derive(Default)]
pub struct Seen {
    order: VecDeque<u64>,
    set: HashSet<u64>,
}

impl Seen {
    /// True the first time `mpdu` is offered.
    pub fn first(&mut self, mpdu: &[u8]) -> bool {
        let h = BuildHasherDefault::<DefaultHasher>::default().hash_one(mpdu);
        if !self.set.insert(h) {
            return false;
        }
        self.order.push_back(h);
        if self.order.len() > SEEN {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

/// Which way a frame goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Upstream drone to ground.
    Down,
    /// Ground to upstream drone.
    Up,
}

/// The direction of a frame heard on adapter `from`, or `None` when it is
/// not the relay's to forward.
pub fn way(mpdu: &[u8], from: u32, up_id: u32, down_id: u32, upstream: u32) -> Option<Way> {
    let link = channel_id_of(mpdu)? >> 8;
    let uplink = link_id_of_ground(upstream);
    if from == up_id && link == upstream {
        Some(Way::Down)
    } else if from == down_id && link == uplink {
        Some(Way::Up)
    } else {
        None
    }
}

/// The ground's uplink link id in the upstream drone's fleet.
fn link_id_of_ground(upstream: u32) -> u32 {
    link_id((upstream >> 8) as u16, SLOT_GROUND)
}

/// The two adapters: upstream, then downstream (the same adapter when there
/// is only one).
pub fn pick_pair(list: &[AdapterInfo], cfg: &RelayConfig) -> Option<(AdapterInfo, AdapterInfo)> {
    let reserved = reserved_paths();
    let up = pick_adapter(list, &cfg.upstream_adapter, &reserved)?.clone();
    let down = if cfg.downstream_adapter == "auto" {
        list.iter()
            .filter(|a| a.id != up.id && a.state == AdapterState::Free)
            .find(|a| !reserved.contains(&a.bus_path))
            .cloned()
            .unwrap_or_else(|| up.clone())
    } else {
        list.iter()
            .find(|a| a.bus_path == cfg.downstream_adapter)?
            .clone()
    };
    Some((up, down))
}

/// The relay's published state (`air-relay.json`).
#[derive(Debug, Default, Clone, Serialize)]
pub struct RelayState {
    pub upstream_slot: u8,
    pub upstream_adapter: String,
    pub upstream_channel: u8,
    pub downstream_adapter: String,
    pub downstream_channel: u8,
    pub single_adapter: bool,
    pub forwarded_down: u64,
    pub forwarded_up: u64,
    pub duplicates: u64,
}

/// Run the relay until shutdown, reconnecting on a fixed cadence.
pub async fn run(cfg: &WfbConfig, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    loop {
        tokio::select! {
            r = run_once(cfg) => {
                tracing::warn!(error = %r.unwrap_err(), "radio.air_relay.down");
            }
            _ = shutdown.wait_for(|s| *s) => return,
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = shutdown.wait_for(|s| *s) => return,
        }
    }
}

async fn request(client: &RadiodClient, m: Msg, what: &str) -> Result<(), String> {
    match client.request(m).await {
        Ok(Msg::Ok { .. } | Msg::OpenAck { .. } | Msg::TxPowerAck { .. }) => Ok(()),
        other => Err(format!("{what}: {other:?}")),
    }
}

/// Open `id`, take its settings and tune it to `channel`.
async fn bring_up(
    client: &RadiodClient,
    id: u32,
    channel: u8,
    cfg: &WfbConfig,
    posture: &Posture,
) -> Result<(), String> {
    let open = Msg::OpenAdapter {
        id,
        fw: FwKind::Normal,
        rx: true,
        tx: true,
    };
    request(client, open, "open").await?;
    let (mode, country) = super::plane_proc::posture_region(posture);
    request(
        client,
        Msg::SetRegulatory { id, mode, country },
        "regulatory",
    )
    .await?;
    let tune = Msg::SetChannel {
        id,
        number: channel,
        width_mhz: 20,
        sec: SecOffset::None,
        fast: false,
    };
    request(client, tune, "channel").await?;
    let dbm = if posture.is_unrestricted() {
        cfg.tx_power_dbm
    } else {
        cfg.tx_power_dbm.min(cfg.tx_power_max_dbm)
    };
    let qdbm = i16::from(dbm) * 4;
    request(client, Msg::SetTxPower { id, qdbm }, "power").await
}

async fn run_once(cfg: &WfbConfig) -> Result<(), String> {
    let r = &cfg.relay;
    let posture = Posture::load(&ados_protocol::paths::config_path());
    let (client, mut pushes) = RadiodClient::connect(&radiod_socket(), "ados-air-relay")
        .await
        .map_err(|e| format!("radio driver: {e}"))?;
    let list = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let (up, down) = pick_pair(&list, r).ok_or("no adapter for the relay")?;
    let single = up.id == down.id;
    let down_channel = if single {
        r.upstream_channel
    } else {
        r.downstream_channel
    };
    let upstream = link_id(cfg.fleet_id, r.upstream_slot);
    bring_up(&client, up.id, r.upstream_channel, cfg, &posture).await?;
    if single {
        // One adapter hears both directions; `way` sorts them.
        let (mask, value) = wfb_filter();
        request(
            &client,
            Msg::SubscribeRx {
                id: up.id,
                mask,
                value,
            },
            "subscribe",
        )
        .await?;
    } else {
        bring_up(&client, down.id, down_channel, cfg, &posture).await?;
        let (mask, value) = link_filter(upstream);
        request(
            &client,
            Msg::SubscribeRx {
                id: up.id,
                mask,
                value,
            },
            "subscribe",
        )
        .await?;
        let (mask, value) = link_filter(link_id_of_ground(upstream));
        request(
            &client,
            Msg::SubscribeRx {
                id: down.id,
                mask,
                value,
            },
            "subscribe",
        )
        .await?;
    }
    let rate = RateSel {
        mcs: r.mcs,
        width_mhz: 20,
        sgi: false,
        ldpc: false,
        stbc: false,
        vht: false,
    };
    let mut state = RelayState {
        upstream_slot: r.upstream_slot,
        upstream_adapter: up.bus_path.clone(),
        upstream_channel: r.upstream_channel,
        downstream_adapter: down.bus_path.clone(),
        downstream_channel: down_channel,
        single_adapter: single,
        ..RelayState::default()
    };
    tracing::info!(state = ?state, "radio.air_relay.up");
    let mut seen = Seen::default();
    let mut publish = tokio::time::interval(PUBLISH_EVERY);
    let path = ados_protocol::paths::air_relay_json();
    loop {
        tokio::select! {
            m = pushes.rx.recv() => {
                let Some(m) = m else { return Err("radio driver connection closed".into()) };
                if m.flags & RX_FLAG_CRC_OK == 0 {
                    continue;
                }
                let Some(w) = way(&m.mpdu, m.id, up.id, down.id, upstream) else { continue };
                if !seen.first(&m.mpdu) {
                    state.duplicates += 1;
                    continue;
                }
                let (to, count) = match w {
                    Way::Down => (down.id, &mut state.forwarded_down),
                    Way::Up => (up.id, &mut state.forwarded_up),
                };
                *count += 1;
                let frame = OutFrame { mpdu: m.mpdu.to_vec(), rate };
                client.send_tx(tx_msg(to, frame, 0));
            }
            ev = pushes.events.recv() => match ev {
                Some(ev) if (ev.id == up.id || ev.id == down.id) && super::plane_proc::lost(ev.kind) => {
                    return Err(format!("adapter {} lost ({:?})", ev.id, ev.kind));
                }
                Some(_) => {}
                None => return Err("radio driver connection closed".into()),
            },
            _ = publish.tick() => {
                let body = serde_json::to_value(&state).unwrap_or_default();
                if let Err(e) = crate::paths::write_sidecar(&path.to_string_lossy(), &body) {
                    tracing::warn!(error = %e, "radio.air_relay.write_failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
