//! Flight-controller link and vehicle-state producer for the ADOS Drone Agent.
//!
//! This crate is the Rust home of the `ados-mavlink` service: it owns the FC
//! serial link, fans every MAVLink frame to the MAVLink IPC socket, and
//! produces the vehicle-state snapshot on the state socket (Contracts A and B
//! in `ados-protocol`).
//!
//! The build lands incrementally. The first module is [`state`] — the vehicle
//! state aggregator that turns the MAVLink message stream into the JSON
//! snapshot the REST layer and cloud relay consume. It is intentionally free of
//! I/O so it can be unit-tested against constructed messages for byte-level
//! parity with the Python producer.

pub mod aux_detections;
pub mod aux_rpc_dedupe;
pub mod aux_rpc_handler;
pub mod aux_tee;
pub mod aux_uplink;
pub mod aux_uplink_consumer;
pub mod cadence;
pub mod camera_pose;
pub mod clock;
pub mod config;
pub mod connection;
#[cfg(unix)]
pub mod daemon;
pub mod demo;
pub mod edge_counts;
pub mod fc_sensors;
pub mod fleet_lan;
pub mod follow_beacon;
pub mod frame_ingest;
pub mod mission_mirror;
pub mod param_cache;
pub mod pilot_link;
pub mod proxies;
pub mod relayed;
pub mod routing;
pub mod rx_frame;
pub mod signing;
pub mod state;
