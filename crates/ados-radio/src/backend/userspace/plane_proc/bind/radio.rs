//! The bind's radio: one radio driver connection that controls the adapter
//! (region, bind channel, power), subscribes to the peer's bind stream and
//! carries the engine `Tunnel` both bind halves run over.

use std::path::Path;

use ados_radio_wire::{FwKind, Msg, SecOffset};
use ados_wfb_engine::{FrameType, KeyPair, OutFrame, RxConfig, Tunnel, TxConfig};

use super::super::{budget_qdbm, channel_filter, connect, posture_region, tx_msg};
use super::{configured_channel, link_id, rate, BindProfile, BIND_KEY};
use crate::backend::userspace::client::{Pushes, RadiodClient};
use crate::backend::userspace::pick_adapter;
use crate::reg_gate::Posture;
use ados_link_model::config::WfbConfig;

/// The published default bind key: every rig that has no `/etc/bind.key`
/// of its own uses it, so any two rigs can bind.
const DEFAULT_BIND_KEY: [u8; 64] = [
    0x46, 0xfa, 0xd2, 0x29, 0xe5, 0x15, 0x8e, 0x85, 0x3f, 0xc5, 0x76, 0x98, 0x4d, 0x60, 0xbe, 0xec,
    0x0b, 0x65, 0x55, 0xd8, 0x6f, 0xb9, 0x09, 0x61, 0xc3, 0x95, 0x2f, 0x76, 0x59, 0x0c, 0xf3, 0x82,
    0xfc, 0xd1, 0x17, 0xc0, 0x4d, 0x58, 0x9d, 0xec, 0x9e, 0xf2, 0xfd, 0xd5, 0x67, 0x9b, 0x8f, 0x0b,
    0x0a, 0xc9, 0x81, 0xd6, 0x14, 0x61, 0x3e, 0xd8, 0x24, 0xc4, 0xd7, 0xb4, 0x92, 0x60, 0x7d, 0x0e,
];

/// The bind keypair: `/etc/bind.key` when the rig has one, else the
/// published default.
pub fn bind_key() -> Result<KeyPair, String> {
    match std::fs::read(Path::new(BIND_KEY)) {
        Ok(bytes) => KeyPair::from_bytes(&bytes).map_err(|e| format!("{BIND_KEY}: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            KeyPair::from_bytes(&DEFAULT_BIND_KEY).map_err(|e| e.to_string())
        }
        Err(e) => Err(format!("{BIND_KEY}: {e}")),
    }
}

/// An open bind radio.
pub struct BindRadio {
    pub client: RadiodClient,
    pub pushes: Pushes,
    pub id: u32,
    pub channel: u8,
    pub tunnel: Tunnel,
}

impl BindRadio {
    /// Send every frame the tunnel produced.
    pub fn send(&self, frames: &mut Vec<OutFrame>) {
        for f in frames.drain(..) {
            self.client.send_tx(tx_msg(self.id, f, 0));
        }
    }
}

async fn request(client: &RadiodClient, m: Msg, what: &str) -> Result<(), String> {
    match client.request(m).await {
        Ok(Msg::Ok { .. } | Msg::OpenAck { .. } | Msg::TxPowerAck { .. }) => Ok(()),
        other => Err(format!("{what}: {other:?}")),
    }
}

/// Open the configured adapter for the bind as `p`'s side and build the
/// tunnel. The radio service is stopped during a bind, so this connection
/// controls the adapter.
pub async fn open(p: BindProfile, client_name: String) -> Result<BindRadio, String> {
    let config_path = ados_protocol::paths::config_path();
    let cfg = WfbConfig::load_from(&config_path);
    let posture = Posture::load(&config_path);
    let channel = configured_channel();
    let key = bind_key()?;

    let (client, pushes) = connect(client_name).await?;
    let list = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let reserved = crate::backend::userspace::reserved_paths();
    let id = pick_adapter(&list, &cfg.adapter, &reserved)
        .map(|a| a.id)
        .ok_or_else(|| format!("no RTL8812EU adapter matches {:?}", cfg.adapter))?;
    let open = Msg::OpenAdapter {
        id,
        fw: FwKind::Normal,
        rx: true,
        tx: true,
    };
    request(&client, open, "open").await?;
    let (mode, country) = posture_region(&posture);
    request(
        &client,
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
    request(&client, tune, "channel").await?;
    let qdbm = budget_qdbm(&cfg);
    request(&client, Msg::SetTxPower { id, qdbm }, "power").await?;
    let (mask, value) = channel_filter(ados_wfb_engine::channel_id(link_id(), p.rx_port));
    request(&client, Msg::SubscribeRx { id, mask, value }, "subscribe").await?;

    // Every rig shares the bind key and a bind runs once, so its sessions keep
    // no epoch: a floor would only refuse the next rig.
    let tx = TxConfig {
        link_id: link_id(),
        radio_port: p.tx_port,
        fec_k: 1,
        fec_n: 2,
        fec_timeout_ms: 0,
        frame_type: FrameType::Data,
        rate: rate(),
        epoch: 0,
    };
    let rx = RxConfig {
        link_id: link_id(),
        radio_port: p.rx_port,
        epoch_floor: 0,
    };
    let tunnel = Tunnel::new(tx, rx, &key).map_err(|e| format!("link engine: {e}"))?;
    Ok(BindRadio {
        client,
        pushes,
        id,
        channel,
        tunnel,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn the_default_bind_key_is_the_published_one() {
        let published = base64::engine::general_purpose::STANDARD
            .decode("RvrSKeUVjoU/xXaYTWC+7AtlVdhvuQlhw5UvdlkM84L80RfATVid7J7y/dVnm48LCsmB1hRhPtgkxNe0kmB9Dg==")
            .unwrap();
        assert_eq!(&DEFAULT_BIND_KEY[..], &published[..]);
    }
}
