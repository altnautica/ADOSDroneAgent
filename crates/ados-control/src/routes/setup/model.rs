//! The wire bodies of the setup routes. `SetupStatus` is the document the
//! setup page, the CLI, the terminal UI and Mission Control all read, so its
//! field names and enum spellings are contract.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Where one onboarding step stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
#[allow(dead_code)] // `blocked` and `not_applicable` are part of the contract.
pub enum SetupStepState {
    Complete,
    NeedsAction,
    Optional,
    Blocked,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SetupStep {
    pub id: String,
    pub label: String,
    pub state: SetupStepState,
    pub detail: String,
    pub action_label: String,
    pub href: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum AccessKind {
    Setup,
    Api,
    MissionControl,
    Video,
    Mavlink,
    Cloud,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum AccessSource {
    Local,
    Hotspot,
    Usb,
    Mdns,
    Cloud,
    Configured,
    Tailscale,
}

/// One address a client can open or dial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SetupAccessUrl {
    pub kind: AccessKind,
    pub label: String,
    pub url: String,
    pub source: AccessSource,
    /// The one setup address a client should lead with.
    pub primary: bool,
    /// The video leg this address plays, empty when it names none.
    pub id: String,
    pub role: String,
    pub codec: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum RemoteProvider {
    None,
    Tailscale,
    Cloudflare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum RemoteState {
    Disabled,
    /// Part of the contract; the tunnel is always read as running or stopped.
    #[allow(dead_code)]
    Configured,
    Running,
    Stopped,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RemoteAccessStatus {
    pub provider: RemoteProvider,
    pub enabled: bool,
    pub configured: bool,
    pub status: RemoteState,
    pub public_urls: Vec<String>,
    pub error: String,
}

/// One video leg the node serves, with the front's own WHEP and HLS paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct VideoStreamAccess {
    pub id: String,
    pub role: String,
    pub codec: String,
    pub whep_url: Option<String>,
    pub hls_url: Option<String>,
}

/// The video block. The pipeline's own verdict outranks the media server's
/// readiness, and only a `running` state carries playable addresses.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct VideoAccess {
    pub state: String,
    pub whep_url: Option<String>,
    pub public_whep_url: Option<String>,
    pub hls_url: Option<String>,
    pub public_hls_url: Option<String>,
    pub recording: bool,
    pub streams: Vec<VideoStreamAccess>,
    pub pipeline_state: Option<String>,
    pub reason: Option<String>,
    pub encoder: Option<String>,
    pub encoder_hw: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MavlinkAccess {
    pub connected: bool,
    pub port: Option<String>,
    pub baud: Option<i64>,
    /// The raw MAVLink WebSocket, which takes a ticket on every profile.
    pub websocket_url: Option<String>,
    pub public_websocket_url: Option<String>,
    pub tcp_url: Option<String>,
    /// Always null: there is no second, gated WebSocket.
    pub authenticated_websocket_path: Option<String>,
    pub authenticated_websocket_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct NetworkStatus {
    pub hostname: String,
    pub mdns_host: String,
    pub api_port: u16,
    pub hotspot_enabled: bool,
    pub hotspot_ssid: String,
    pub local_ips: Vec<String>,
    pub uplink_kind: Option<String>,
    pub wifi_ssid: Option<String>,
    pub rssi_dbm: Option<i64>,
    pub ip_addresses: BTreeMap<String, String>,
}

/// A profile the wizard offers and the detector picks from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum WizardProfile {
    Drone,
    GroundStation,
    Visor,
}

impl WizardProfile {
    /// In the order a tie is broken.
    pub const ALL: [Self; 3] = [Self::Drone, Self::GroundStation, Self::Visor];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Drone => "drone",
            Self::GroundStation => "ground_station",
            Self::Visor => "visor",
        }
    }

    /// The profile `raw` names, in either spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().replace('-', "_");
        Self::ALL.into_iter().find(|p| p.as_str() == raw)
    }
}

/// A ground station's receive role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum GroundRole {
    Direct,
    Relay,
    Receiver,
}

impl GroundRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relay => "relay",
            Self::Receiver => "receiver",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Direct, Self::Relay, Self::Receiver]
            .into_iter()
            .find(|r| r.as_str() == raw)
    }
}

/// Which branch of the detection picked the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum DetectSource {
    Detected,
    Tiebreaker,
    /// Part of the contract: a stored detection may carry it.
    Override,
    Default,
}

/// Who chose the profile the node reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum ProfileSource {
    Detected,
    Tiebreaker,
    Override,
    Default,
    User,
}

impl From<DetectSource> for ProfileSource {
    fn from(source: DetectSource) -> Self {
        match source {
            DetectSource::Detected => Self::Detected,
            DetectSource::Tiebreaker => Self::Tiebreaker,
            DetectSource::Override => Self::Override,
            DetectSource::Default => Self::Default,
        }
    }
}

/// The stored hardware fingerprint, shaped for the wizard's profile step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ProfileSuggestion {
    pub detected: WizardProfile,
    pub source: DetectSource,
    pub ground_role_hint: GroundRole,
    pub ground_score: i64,
    pub air_score: i64,
    pub visor_score: i64,
    pub signals: BTreeMap<String, bool>,
    /// The operator set an explicit profile.
    pub confirmed: bool,
    pub detected_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum HardwareState {
    Ok,
    Missing,
    Warning,
    Checking,
    #[default]
    Unknown,
}

/// One row of the hardware check.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HardwareCheckItem {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub state: HardwareState,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub fix_hint: String,
}

/// The per-profile hardware readout. Also the persisted snapshot
/// `ados hardware show` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HardwareCheckStatus {
    pub profile: String,
    #[serde(default)]
    pub ground_role: String,
    #[serde(default)]
    pub items: Vec<HardwareCheckItem>,
    /// ISO 8601.
    #[serde(default)]
    pub last_run: String,
}

/// What a setup action came to: a 200 whatever the outcome, with the verdict in
/// `ok`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SetupActionResult {
    pub ok: bool,
    pub message: String,
    pub data: Map<String, Value>,
}

impl SetupActionResult {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            data: Map::new(),
        }
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            ..Self::ok(message)
        }
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.data.insert(key.to_string(), value.into());
        self
    }
}

/// Whether the wizard has nothing left to decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
#[allow(dead_code)] // A running agent is always configured; the rest is contract.
pub enum SetupState {
    Auto,
    NeedsReview,
    Configured,
}

/// `GET /api/v1/setup/status`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SetupStatus {
    pub version: String,
    pub device_id: String,
    pub device_name: String,
    pub profile: String,
    pub ground_role: String,
    pub setup_complete: bool,
    pub setup_finalized: bool,
    /// The operator left the wizard for Home without finishing it.
    pub setup_skipped: bool,
    pub setup_state: SetupState,
    pub profile_source: ProfileSource,
    pub completion_percent: i64,
    pub next_action: String,
    pub steps: Vec<SetupStep>,
    pub access_urls: Vec<SetupAccessUrl>,
    pub network: NetworkStatus,
    pub mavlink: MavlinkAccess,
    pub video: VideoAccess,
    pub remote_access: RemoteAccessStatus,
    pub profile_suggestion: ProfileSuggestion,
    pub hardware_check: Option<HardwareCheckStatus>,
    pub skipped_steps: Vec<String>,
    pub paired: bool,
    /// The host a client elsewhere on the network should dial; empty when the
    /// node has none to offer.
    pub lan_host: String,
}
