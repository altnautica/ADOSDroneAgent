//! The response bodies of the vision routes. Every struct declares its fields
//! in sorted key order, the byte order the routes' former `json!` bodies had.

use ados_protocol::framebus::{ModelExecution, ModelKind};
use serde::Serialize;

/// `POST /api/vision/designate` answer. Fields in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Designated {
    pub camera_id: String,
    pub designated: bool,
    pub track_id: Option<u64>,
}

/// `POST /api/vision/demand` answer: the lease state the engine applied.
/// Fields in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DemandApplied {
    pub camera_id: String,
    pub detecting: bool,
    /// `detection`, `depth` or `surfaces`.
    pub kind: String,
    pub until_ms: Option<u64>,
}

/// `GET /api/vision/status`. Every key is snake_case, in sorted wire order.
/// The sidecar blocks (`detection`, `depth`, `source_errors`) are the engine's
/// work sidecar entries as it writes them.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VisionEngineStatus {
    pub backend: Option<String>,
    pub backend_reason: Option<String>,
    /// True when the requested backend is not in this build at all.
    pub backend_runtime_missing: bool,
    /// `ready`, `mock` or `unavailable`.
    pub backend_state: String,
    pub depth: Option<serde_json::Value>,
    pub detection: Option<serde_json::Value>,
    pub live_inputs: Option<u32>,
    pub model_count: usize,
    pub models: Vec<VisionModel>,
    pub npu_utilization_pct: Option<f64>,
    pub source_errors: Vec<serde_json::Value>,
    /// Whether detections are tracked: off, none carries a track id and a
    /// designation is refused. Null when the engine does not say.
    pub tracker_enabled: Option<bool>,
}

/// One registered model as the vision routes serve it. Fields in sorted wire
/// order. `fps` and `latency_ms` are null until the model has run.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VisionModel {
    pub backend_loaded: bool,
    pub execution: ModelExecution,
    pub fps: Option<f64>,
    pub id: String,
    pub is_inference_capable: bool,
    pub kind: ModelKind,
    pub latency_ms: Option<f64>,
    pub output_classes: Vec<String>,
}

/// `GET /api/vision/capabilities`: the list mode (no query) or the
/// single-capability resolution (`?kind=..[&class=..]`).
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum VisionCapabilities {
    Resolved(VisionCapabilityResolved),
    List(VisionCapabilityList),
}

/// One resolved capability. Fields in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VisionCapabilityResolved {
    pub available: bool,
    pub class: Option<String>,
    pub kind: ModelKind,
    pub model: Option<VisionModel>,
}

/// The registered models grouped by task.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VisionCapabilityList {
    pub capabilities: Vec<VisionCapabilityGroup>,
}

/// The models of one task, with the union of their classes. Fields in sorted
/// wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VisionCapabilityGroup {
    pub classes: Vec<String>,
    pub is_inference_capable: bool,
    pub kind: ModelKind,
    pub models: Vec<VisionModel>,
}
