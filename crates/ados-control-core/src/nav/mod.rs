//! The navigation hub: the latest value of each nav-stream kind, the live
//! occupancy tiles, the view leases and the follow events.
//!
//! The plugin host's event export ([`crate::ipc::plugin_events_client`]) and the
//! vision depth broadcast ([`crate::ipc::vision_depth_client`]) feed it; host
//! modules (the pilot ingest, the AR scene producer) publish into it through
//! [`NavHub::ingest_host`]. The nav routes, the sensor routes and the AR scene
//! read it. The `nav` kind gains `pose_age_ms`, Navigation's pose age from its
//! `navigation` telemetry channel (see [`pose_age`]).

mod hub;
pub mod lidar_watch;
pub mod pose_age;
mod tiles;
pub mod topics;
pub mod view;

pub use hub::{ClientView, NavHub, NavKind, Sent, DEPTH_CAMERA_STALE_MS, KIND_COUNT};
pub use lidar_watch::{LidarStatus, LidarView};
pub use tiles::MAX_TILES;
pub use topics::{
    route, Routed, EXPORT_TOPICS, FOLLOW_ME_ID, NAVIGATION_ID, TOPIC_LIDAR, TOPIC_SCAN,
};
pub use view::{LeaseHolder, ViewDemand, ViewLease, VIEW_LAYERS, VIEW_LEASE_TTL};
