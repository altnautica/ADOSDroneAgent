// The wfb-stats sidecar body is a single large `serde_json::json!` object; its
// field count exceeds the default macro recursion limit (as in the sibling
// ados-radio crate).
#![recursion_limit = "256"]

//! Ground-station data-plane: WFB receive, channel acquisition, video fan-out,
//! and the self-healing mesh. Modules are added incrementally; this is the
//! crate root.
//!
//! The radio adapter lifecycle and the FHSS/TX-liveness machinery live in the
//! sibling `ados-radio` crate; this crate owns the receive-side glue: the video
//! UDP fan-out, the Contract-E sidecar files, the channel-acquisition receive
//! loop + presence cache, the batman-adv mesh + relay/receiver FEC supervision,
//! and the mesh tap-to-pair crypto.

pub mod acquire;
pub mod adapter_plan;
#[cfg(unix)]
pub mod app_lane;
pub mod aux_consumer;
pub mod aux_peers;
#[cfg(unix)]
pub mod cmdsock;
// The service entry (signal handling is unix-only; the pure-logic core above
// still builds and tests on a non-Linux host).
pub mod daemon;
pub mod fanout;
pub mod fleet;
pub mod fleet_hero;
pub mod fleet_identity_policy;
mod forwarder;
pub mod gs_config;
pub mod link_feedback;
pub mod mdns;
pub mod mesh;
pub mod mesh_events;
pub mod pair_state;
pub mod pairing;
pub mod paths;
#[cfg(unix)]
pub mod pilot_relay;
pub mod presence;
pub mod receiver;
pub mod relay;
mod role_radio;
pub mod uplink;
pub mod watchdog;
pub mod wfb_rx;

pub use acquire::{AcquireState, ChannelAcquirer};
pub use ados_protocol::aux_rpc_proxy::{
    AuxRpcProxy, AuxRpcResponseIngest, RpcError, RpcResponseOwned, RPC_DEFAULT_TIMEOUT,
};
pub use aux_consumer::{
    run_aux_consumer, supervise_aux_consumer, AuxCounters, AuxCountersSnapshot, AuxLane, AuxSinks,
    AuxSinksOwned,
};
pub use fanout::{run_default_fanout, run_fanout};
pub use fleet::{
    is_valid_device_id, FleetRegistry, FleetSlot, FLEET_MAX_SLOTS, FLEET_RECONCILE_INTERVAL,
    FLEET_REGISTRY_PATH,
};
pub use fleet_hero::{hero_path, read_hero_from, write_hero_to, FleetHero};
pub use gs_config::GroundStationConfig;
pub use mesh::{get_current_role, MeshSnapshot};
pub use pairing::{decrypt_invite, encrypt_invite, InviteBundle};
pub use presence::GsPresenceCache;
pub use receiver::ReceiverState;
pub use relay::RelayState;
pub use watchdog::ValidPacketWatchdog;
pub use wfb_rx::WfbRxManager;
