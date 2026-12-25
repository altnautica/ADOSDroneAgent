//! What the agent's daemons share about the links between a node, its peers and
//! its operator.
//!
//! Each daemon owns its own process; none depends on another. The facts two of
//! them must agree on live here:
//!
//! * [`config`]: the `video.wfb` radio config, fleet addressing and the reserved
//!   loopback ports.
//! * [`keys`]: where the link keys live and the one rule for reading them.
//! * [`hop`]: the control-plane frames both ends of the radio speak (hop,
//!   presence, capabilities) and the state that follows them.
//! * [`mcs`], [`tiers`]: the rates the link steps between.
//! * [`link_quality`], [`link_state`], [`link_proof`]: what the receive counters
//!   say about the link.
//! * [`bind_state`]: whether a bind owns the adapter.
//! * [`roles`], [`mesh_journal`]: the ground station's mesh roles, their units
//!   and the mesh-event journal.
//! * [`encoder`]: the video encoder's attention state and command client.
//! * [`swarm_feed`]: the shape of the published neighbour table.
//! * [`pic_view`], [`control_mode`], [`rc_identity`]: who holds the controls, in
//!   which mode, and which pad is an RC transmitter.
//!
//! No daemon logic lives here, and this crate depends on no daemon.

pub mod bind_state;
pub mod config;
pub mod control_mode;
pub mod encoder;
pub mod hop;
pub mod keys;
pub mod link_proof;
pub mod link_quality;
pub mod link_state;
pub mod mcs;
pub mod mesh_journal;
pub mod pic_view;
pub mod rc_identity;
pub mod roles;
pub mod swarm_feed;
pub mod tiers;
