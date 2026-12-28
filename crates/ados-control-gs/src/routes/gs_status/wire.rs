//! The `/status` body and its blocks.

use super::*;

/// `GET /status`: the OLED-aligned composite snapshot.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GroundStationStatus {
    pub gcs: GcsClients,
    /// `appliance` (a dedicated box) or `personal` (somebody's own computer).
    pub host_kind: &'static str,
    /// The live radio link view off `wfb-stats.json`, merged over the
    /// disconnected base, with `pair_rearm` beside the link diagnosis. The
    /// radio service owns the snapshot keys; they pass through.
    pub link: Value,
    pub mesh: StatusMesh,
    pub network: NetworkView,
    pub paired_drone: PairedDrone,
    /// Always `ground-station`, the runtime profile's canonical spelling.
    pub profile: &'static str,
    pub recording: bool,
    /// The relay-proxy lane counters; `null` on a node that never built a
    /// proxy (no aux egress).
    pub relay_proxy: Value,
    pub role: RoleBlock,
    pub share_on_lan: bool,
    pub system: SystemBlock,
    /// The radio service's uplink record (which ground transmits), passed
    /// through; `null` while the radio is not reporting.
    pub uplink: Value,
    pub video: VideoRecording,
}

/// The GCS-client block: no client is tracked here, so it is always empty.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GcsClients {
    pub clients: Vec<Value>,
    pub pic_id: (),
}

/// The paired drone's identity. The flight readouts are not tracked here and
/// are always `null`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PairedDrone {
    /// The station's radio is ready on its own fleet key and no drone has that
    /// key yet.
    pub awaiting_drone: bool,
    pub battery_pct: (),
    /// The paired drone, surfaced only while the station holds a complete key.
    pub device_id: Option<String>,
    pub fc_mode: (),
    pub gps_sats: (),
    /// The `rx.key` public-key fingerprint, `null` while unpaired.
    pub key_fingerprint: Option<String>,
}

/// The mesh role block.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RoleBlock {
    /// The config's `ground_station.role` (default `direct`).
    pub configured: String,
    /// The live role sentinel; clients that drive state decisions read this.
    pub current: String,
    /// Whether an attached radio can carry the mesh.
    pub mesh_capable: bool,
    pub supported: &'static [&'static str],
}

/// The recorder state, mirrored under `video`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoRecording {
    /// Whether video is being written right now; false while a wanted recording
    /// waits for the stream or for free space.
    pub capturing: bool,
    pub recording: bool,
    pub recording_filename: Option<String>,
}

/// The `/status` mesh block: the projected mesh state on a relay or receiver,
/// the empty object on a direct node.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum StatusMesh {
    Mesh(MeshBlock),
    Direct(NoMesh),
}

/// The empty object a direct node reports for `mesh`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct NoMesh {}
