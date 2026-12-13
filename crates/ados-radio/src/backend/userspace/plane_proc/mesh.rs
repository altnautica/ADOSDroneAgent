//! The raw-injection mesh carrier over the radio driver: a TAP interface the
//! ground station adds to batman-adv, bridged to an engine stream so mesh
//! traffic needs no 802.11s join or wpa_supplicant.
//!
//! Every node transmits on radio port [`MESH_PORT`] under its own link id
//! (the link domain `<mesh id>/<device id>`), so each sender is its own wfb
//! session and receivers keep one decoder per peer; a shared link id would
//! make every receiver re-key on every other sender's session. All members
//! share one keypair derived from the mesh pre-shared key, so only members
//! decode or forge frames.

use std::path::{Path, PathBuf};

use ados_radio_wire::RX_MATCH_LEN;
use ados_wfb_engine::{hash_link_domain, KeyPair, RateSel};
use sha2::{Digest, Sha256};

/// Radio port every mesh frame travels on.
pub const MESH_PORT: u8 = 0x40;
/// The TAP interface batman-adv takes as its hard interface.
pub const MESH_IFNAME: &str = "adosmesh0";
/// Ethernet header the TAP adds to every tunnel packet.
const ETH_HEADER: usize = 14;
/// Most peers kept decoding at once; the longest-quiet peer makes room.
pub const MAX_PEERS: usize = 64;

/// The TAP MTU: the tunnel's largest packet less the Ethernet header.
pub fn tap_mtu() -> usize {
    ados_wfb_engine::TUN_MTU - ETH_HEADER
}

/// This node's link id on mesh `mesh_id`.
pub fn node_link_id(mesh_id: &str, device_id: &str) -> u32 {
    hash_link_domain(&format!("{mesh_id}/{device_id}"))
}

/// The members' shared keypair from the mesh pre-shared key: a secret drawn
/// from the key and, as the peer, its own public half, so every member opens
/// every other member's session.
pub fn group_keypair(psk: &[u8]) -> KeyPair {
    let mut h = Sha256::new();
    h.update(b"ados/mesh/raw-carrier/v1\n");
    h.update(psk);
    let secret: [u8; 32] = h.finalize().into();
    let public = KeyPair {
        secret,
        peer_public: [0; 32],
    }
    .public();
    KeyPair {
        secret,
        peer_public: public,
    }
}

/// Receive subscription for every frame on `port`, whatever its link id.
pub fn port_filter(port: u8) -> ([u8; RX_MATCH_LEN], [u8; RX_MATCH_LEN]) {
    let (mut mask, mut value) = ([0u8; RX_MATCH_LEN], [0u8; RX_MATCH_LEN]);
    mask[10..12].fill(0xff);
    value[10..12].copy_from_slice(b"WB");
    mask[15] = 0xff;
    value[15] = port;
    (mask, value)
}

/// Mesh frames go at a rate every member decodes: MCS 1, 20 MHz, no LDPC or
/// STBC, FEC 1/2 on top.
pub fn rate() -> RateSel {
    RateSel {
        mcs: 1,
        width_mhz: 20,
        sgi: false,
        ldpc: false,
        stbc: false,
        vht: false,
    }
}

/// How the carrier uses its adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshRadio {
    /// A mesh adapter of its own: the carrier controls it and tunes `channel`.
    Dedicated { channel: u8 },
    /// The node's one adapter, controlled by the video link: the carrier
    /// rides the link's channel and transmits only in its share of each
    /// [`SLOT_CYCLE_MS`] cycle.
    Shared { pct: u8 },
}

/// One video-and-mesh cycle on a shared adapter.
pub const SLOT_CYCLE_MS: u64 = 50;
/// The bounds of `ground_station.mesh.share_pct`.
pub const SHARE_PCT: std::ops::RangeInclusive<u8> = 5..=50;

/// Whether a shared adapter is in its mesh window at host-monotonic
/// `now_ms`: the last `pct` percent of each cycle. The rest of the cycle is
/// left to the video link; reception runs throughout.
pub fn in_mesh_window(now_ms: u64, pct: u8) -> bool {
    let pct = u64::from(pct.clamp(*SHARE_PCT.start(), *SHARE_PCT.end()));
    now_ms % SLOT_CYCLE_MS >= SLOT_CYCLE_MS - SLOT_CYCLE_MS * pct / 100
}

/// `ados-wfb-plane mesh <adapter> <channel | share:<pct>> <key file> <mesh id>
/// <device id>`: the adapter's USB path, the 5 GHz channel of a dedicated
/// adapter or the mesh share of a shared one, the 64-byte group key file the
/// bring-up wrote, and the two names that make this node's link id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshArgs {
    pub adapter: String,
    pub radio: MeshRadio,
    pub key: PathBuf,
    pub mesh_id: String,
    pub device_id: String,
}

impl MeshArgs {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let [adapter, radio, key, mesh_id, device_id] = args else {
            return Err(
                "usage: mesh <adapter> <channel|share:<pct>> <key file> <mesh id> <device id>"
                    .into(),
            );
        };
        let radio = match radio.strip_prefix("share:") {
            Some(p) => match p.parse() {
                Ok(pct) if SHARE_PCT.contains(&pct) => MeshRadio::Shared { pct },
                _ => return Err(format!("bad mesh share {radio:?}")),
            },
            None => MeshRadio::Dedicated {
                channel: radio
                    .parse()
                    .map_err(|_| format!("bad mesh channel {radio:?}"))?,
            },
        };
        Ok(Self {
            adapter: adapter.clone(),
            radio,
            key: Path::new(key).to_path_buf(),
            mesh_id: mesh_id.clone(),
            device_id: device_id.clone(),
        })
    }

    /// The arguments as the bring-up passes them.
    pub fn to_args(&self) -> Vec<String> {
        let radio = match self.radio {
            MeshRadio::Dedicated { channel } => channel.to_string(),
            MeshRadio::Shared { pct } => format!("share:{pct}"),
        };
        vec![
            "mesh".into(),
            self.adapter.clone(),
            radio,
            self.key.to_string_lossy().into_owned(),
            self.mesh_id.clone(),
            self.device_id.clone(),
        ]
    }
}

/// The adapter (USB path) the video link picks on the radio driver: what a
/// node with no adapter of its own for the mesh shares. `None` when the
/// daemon is unreachable or holds no matching adapter.
pub async fn link_adapter(client: &str) -> Option<String> {
    let (client, _pushes) = super::connect(client.to_string()).await.ok()?;
    let Ok(ados_radio_wire::Msg::AdapterList(list)) =
        client.request(ados_radio_wire::Msg::ListAdapters).await
    else {
        return None;
    };
    let want = crate::config::WfbConfig::load_from(&ados_protocol::paths::config_path()).adapter;
    crate::backend::userspace::pick_adapter(
        &list,
        &want,
        &crate::backend::userspace::reserved_paths(),
    )
    .map(|a| a.bus_path.clone())
}

#[cfg(target_os = "linux")]
pub use linux::run;

#[cfg(not(target_os = "linux"))]
pub async fn run(_args: &MeshArgs) -> Result<(), String> {
    Err("the mesh carrier needs a Linux TAP device".into())
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_node_has_its_own_link_and_members_share_a_key() {
        assert_ne!(node_link_id("m", "a"), node_link_id("m", "b"));
        assert_eq!(node_link_id("m", "a"), node_link_id("m", "a"));
        let (a, b) = (group_keypair(b"psk"), group_keypair(b"psk"));
        assert!(a == b);
        assert_eq!(a.peer_public, a.public(), "every member is its own peer");
        assert_ne!(group_keypair(b"other").secret, a.secret);
    }

    #[test]
    fn the_filter_matches_the_port_byte_of_any_channel_id() {
        let (mask, value) = port_filter(MESH_PORT);
        let mut hdr = Vec::new();
        for link in [1u32, 0x00ab_cdef] {
            hdr.clear();
            ados_wfb_engine::frame::write_header(
                &mut hdr,
                ados_wfb_engine::FrameType::Data,
                ados_wfb_engine::channel_id(link, MESH_PORT),
                0,
            );
            assert!((0..RX_MATCH_LEN).all(|i| hdr[i] & mask[i] == value[i]));
        }
        hdr.clear();
        ados_wfb_engine::frame::write_header(
            &mut hdr,
            ados_wfb_engine::FrameType::Data,
            ados_wfb_engine::channel_id(1, 0),
            0,
        );
        assert!(!(0..RX_MATCH_LEN).all(|i| hdr[i] & mask[i] == value[i]));
    }

    #[test]
    fn arguments_round_trip() {
        let mut a = MeshArgs {
            adapter: "1-1.3".into(),
            radio: MeshRadio::Dedicated { channel: 36 },
            key: "/run/ados/mesh/carrier.key".into(),
            mesh_id: "ados-gs-mesh".into(),
            device_id: "gs-1".into(),
        };
        assert_eq!(MeshArgs::parse(&a.to_args()[1..]).unwrap(), a);
        a.radio = MeshRadio::Shared { pct: 20 };
        assert_eq!(a.to_args()[2], "share:20");
        assert_eq!(MeshArgs::parse(&a.to_args()[1..]).unwrap(), a);
        assert!(MeshArgs::parse(&["x".into()]).is_err());
        let mut bad = a.to_args();
        for share in ["share:4", "share:51", "share:x"] {
            bad[2] = share.into();
            assert!(MeshArgs::parse(&bad[1..]).is_err(), "{share}");
        }
    }

    #[test]
    fn a_shared_adapter_transmits_mesh_only_in_the_tail_of_each_cycle() {
        let open: Vec<u64> = (0..100).filter(|&t| in_mesh_window(t, 20)).collect();
        assert_eq!(open.len(), 20, "20 % of two 50 ms cycles");
        assert_eq!(open.first(), Some(&40));
        assert!(open.contains(&49) && open.contains(&90) && !open.contains(&50));
        assert_eq!((0..50).filter(|&t| in_mesh_window(t, 50)).count(), 25);
        assert_eq!(
            (0..50).filter(|&t| in_mesh_window(t, 1)).count(),
            2,
            "clamped to 5 %"
        );
    }
}
