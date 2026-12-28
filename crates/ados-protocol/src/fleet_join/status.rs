//! Where a drone stands with the ground station it joins, for its status.

use serde::{Deserialize, Serialize};

/// The `fleet-join` sidecar's body version.
pub const JOIN_STATUS_VERSION: u16 = 1;

/// How far a drone's join has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JoinState {
    /// Holding a join file the ground station has not answered yet.
    Joining,
    /// Registered with the ground station.
    Joined,
    /// The ground station, or this drone, turned the join down. The drone
    /// keeps asking.
    Refused,
}

/// The `fleet-join` sidecar. Names no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinStatus {
    pub version: u16,
    pub updated_at_unix: u64,
    pub state: JoinState,
    /// What it waits for or why it was refused, in words an operator can act on.
    pub reason: Option<String>,
    /// The slot the ground station issued.
    pub slot: Option<u8>,
    pub gs_device_id: Option<String>,
    /// The hotspot's network name.
    pub ssid: Option<String>,
}
