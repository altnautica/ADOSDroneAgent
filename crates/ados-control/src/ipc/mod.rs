//! IPC client seams the route surface reads + writes.
//!
//! The status and telemetry routes do not hold vehicle state themselves; the
//! MAVLink service owns it and publishes a snapshot on `/run/ados/state.sock`.
//! [`state_client`] is the read side of that seam: it connects, decodes the
//! self-describing snapshot frame (newline JSON or length-prefixed msgpack), and
//! holds the latest snapshot for a route to project. It only ever reads, and a
//! missing socket is normal (an idle or unpaired agent before the state hub is
//! up), so the routes degrade to an empty snapshot rather than fail.
//!
//! [`mavlink_client`] is the write side of the command seam: the command route
//! builds a MAVLink frame and writes it length-prefixed to
//! `/run/ados/mavlink.sock`, which the router forwards to the FC. An absent
//! socket returns an error the route maps to a 503 (no FC link), so a command is
//! never silently dropped.
//!
//! [`logd_client`] is the read side of the hardware-store seam: the status route
//! reads the most-recent CPU / memory / disk / temperature snapshots back from
//! the logging store's query socket (the continuous collector samples them), so
//! the surface never probes the host itself. A missing store falls back to a
//! direct host read, and any field neither source measured is served as `null`.
//!
//! [`cmd`] is the one bounded exchange with the sibling daemons' newline-JSON
//! command sockets; [`pilot_client`] is the bounded request/reply on the
//! pilot's msgpack command socket.
//!
//! [`swarm_client`] is the read side of the swarm-bus seam: `ados-swarmbus` owns
//! `/run/ados/swarm.sock` and publishes the fleet's neighbour table there at 2 Hz.
//! Same posture as the state client — read-only, absent socket is normal, the route
//! degrades to a structurally-complete empty table rather than failing.
//!
//! [`plugin_events_client`] is the read side of the plugin event-bus export
//! (seam K, contract `plugin.events`): the plugin host serves its bus on a
//! root-only socket and this client feeds the navigation, mapping and follow
//! topics into the [`crate::routes::nav::NavHub`] the nav routes serve. Same
//! posture: read-only, an absent socket is normal and the routes report `null`.

pub mod cmd;
pub mod logd_client;
pub mod mavlink_client;
pub mod pilot_client;
pub mod plugin_control_client;
pub mod plugin_events_client;
pub mod state_client;
pub mod swarm_client;
pub mod vision_client;
pub mod vision_depth_client;

pub use logd_client::LogdQueryClient;
pub use mavlink_client::{AckStream, FrameRead, MavlinkIpcClient};
pub use plugin_control_client::{PluginControlClient, PluginControlError};
pub use plugin_events_client::{default_events_socket, PluginEventsHandle};
pub use state_client::StateIpcClient;
pub use swarm_client::{default_swarm_socket, SwarmIpcClient, SwarmIpcHandle};
pub use vision_client::VisionIpcClient;
