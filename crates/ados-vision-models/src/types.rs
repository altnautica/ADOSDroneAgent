//! Registry metadata, download progress, and the rules that match a model
//! variant to this board.

use std::io::Read;
use std::path::Path;

use ados_config::vision::rknn_platform;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Where a model download stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(rename = "ModelDownloadState")]
pub enum DownloadState {
    #[default]
    Idle,
    Downloading,
    Completed,
    Failed,
}

impl DownloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Downloading => "downloading",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// A snapshot of one model download.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DownloadProgress {
    pub state: DownloadState,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub speed_bps: f64,
    pub eta_seconds: f64,
    pub error: Option<String>,
}

impl DownloadProgress {
    /// Completion in percent, capped at 100; 0 when the size is unknown.
    pub fn percent(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.bytes_downloaded as f64 / self.total_bytes as f64 * 100.0).min(100.0)
    }

    /// The wire form the status route serves.
    pub fn to_wire(&self) -> DownloadStatus {
        DownloadStatus {
            bytes_downloaded: self.bytes_downloaded,
            error: self.error.clone(),
            eta_seconds: self.eta_seconds.round_ties_even() as i64,
            percent: (self.percent() * 10.0).round_ties_even() / 10.0,
            speed_bps: self.speed_bps.round_ties_even() as i64,
            state: self.state,
            total_bytes: self.total_bytes,
        }
    }
}

/// One model download's progress on the wire, fields in sorted-key order.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[schemars(rename = "ModelDownloadStatus")]
pub struct DownloadStatus {
    pub bytes_downloaded: u64,
    /// Why the download failed; `null` otherwise.
    pub error: Option<String>,
    pub eta_seconds: i64,
    /// Completion in percent, one decimal, capped at 100.
    pub percent: f64,
    pub speed_bps: i64,
    pub state: DownloadState,
    /// The download's size; 0 while unknown.
    pub total_bytes: u64,
}

/// One model of the registry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    /// `detection`, `tracking`, `depth`, `segmentation`.
    pub task: String,
    /// The class names in output order, for a variant that names none.
    pub classes: Vec<String>,
    /// The registry's variant objects, as published.
    pub variants: Vec<Value>,
    /// The registry marks this the recommended default for its task.
    pub recommended: bool,
    /// The runtimes this model is the recommended default for.
    pub recommended_for: Vec<String>,
    /// For benchmarks and explicit installs only, never a default.
    pub benchmark_only: bool,
}

fn str_field(m: &Value, key: &str) -> String {
    m.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// The string list at `key`; `None` when it is absent or empty.
pub(crate) fn strings(m: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    let list = m.get(key)?.as_array()?;
    (!list.is_empty()).then(|| list.iter().map(text_of).collect())
}

/// Python truthiness of an optional JSON value (the registry and catalog
/// files were written for a truthiness reader).
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A JSON scalar as the text a registry comparison reads (`"rk3588"` for a
/// string, the literal for anything else).
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl ModelInfo {
    /// Build from one registry entry; absent keys take the defaults.
    pub fn from_registry(m: &Value) -> Self {
        Self {
            id: str_field(m, "id"),
            name: str_field(m, "name"),
            description: str_field(m, "description"),
            task: str_field(m, "task"),
            classes: m
                .as_object()
                .and_then(|m| strings(m, "classes"))
                .unwrap_or_default(),
            variants: m
                .get("variants")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            recommended: truthy(m.get("recommended")),
            recommended_for: m
                .get("recommended_for")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(text_of).collect())
                .unwrap_or_default(),
            benchmark_only: truthy(m.get("benchmark_only")),
        }
    }

    /// The wire form the list route serves.
    pub fn to_wire(&self) -> RegistryModel {
        RegistryModel {
            benchmark_only: self.benchmark_only,
            description: self.description.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            recommended: self.recommended,
            recommended_for: self.recommended_for.clone(),
            task: self.task.clone(),
            variants: self.variants.clone(),
        }
    }

    /// The variant objects (a non-object entry is skipped).
    pub fn variant_objects(&self) -> impl Iterator<Item = &Map<String, Value>> {
        self.variants.iter().filter_map(Value::as_object)
    }
}

/// One registry model on the wire, fields in sorted-key order.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct RegistryModel {
    /// For benchmarks and explicit installs only, never a default.
    pub benchmark_only: bool,
    pub description: String,
    pub id: String,
    pub name: String,
    /// The registry marks this the recommended default for its task.
    pub recommended: bool,
    /// The runtimes this model is the recommended default for.
    pub recommended_for: Vec<String>,
    /// `detection`, `tracking`, `depth`, `segmentation`.
    pub task: String,
    /// The registry's variant objects, as the registry publishes them.
    pub variants: Vec<Value>,
}

/// The model cache's size against its ceiling, fields in sorted-key order.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[schemars(rename = "ModelCacheUsage")]
pub struct CacheUsage {
    pub max_bytes: u64,
    pub max_mb: u64,
    pub used_bytes: u64,
    /// One decimal.
    pub used_mb: f64,
}

/// The `GET /api/vision/models` body, fields in sorted-key order.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct VisionModelList {
    /// The selected detector model id; `null` when none is set.
    pub active: Option<String>,
    pub cache: CacheUsage,
    /// The operator-uploaded models, each its upload catalog entry.
    pub custom: Vec<Value>,
    /// The installed models: the upload catalog entries (marked `custom`),
    /// then each model file by name (`id`, `filename`, `size_bytes`,
    /// `format`, and the owning registry model's `task` and `registry_id`).
    pub installed: Vec<Value>,
    pub registry: Vec<RegistryModel>,
}

/// The models of a registry document: a bare list, or an object's `models`.
pub fn registry_models(doc: &Value) -> Vec<ModelInfo> {
    let list = match doc {
        Value::Array(a) => Some(a),
        Value::Object(o) => o.get("models").and_then(Value::as_array),
        _ => None,
    };
    list.map(|a| a.iter().map(ModelInfo::from_registry).collect())
        .unwrap_or_default()
}

/// The model runtimes this board can run, most preferred first, from the
/// configured vision backend: an explicit `rknn` / `hailo` / `onnx` runs only
/// that, `onnx-cuda` runs `onnx` model files, and `auto` runs an attached
/// Hailo accelerator (`hailo`), the NPU sidecar (`rknn`) when the board names
/// an RKNN `platform`, then the ONNX backend. `None` (no preference) for the
/// `mock` backend.
pub fn available_runtimes(
    backend: &str,
    platform: Option<&str>,
    has_hailo: bool,
) -> Option<Vec<&'static str>> {
    match backend {
        "rknn" => Some(vec!["rknn"]),
        "hailo" => Some(vec!["hailo"]),
        "onnx" | "onnx-cuda" => Some(vec!["onnx"]),
        "auto" => {
            let accelerators = [("hailo", has_hailo), ("rknn", platform.is_some())];
            let mut runtimes: Vec<&'static str> = accelerators
                .into_iter()
                .filter_map(|(runtime, present)| present.then_some(runtime))
                .collect();
            runtimes.push("onnx");
            Some(runtimes)
        }
        _ => None,
    }
}

/// Whether a registry variant loads on a board of RKNN `platform`: only an
/// `rknn` variant naming a `platform` is restricted, to that platform.
pub fn variant_fits_platform(variant: &Map<String, Value>, platform: Option<&str>) -> bool {
    let want = variant.get("platform");
    if variant.get("runtime").and_then(Value::as_str) != Some("rknn") || !truthy(want) {
        return true;
    }
    let want = want.map(text_of).unwrap_or_default().to_lowercase();
    platform == Some(want.as_str())
}

fn min_tops(v: &Map<String, Value>) -> f64 {
    v.get("min_tops").and_then(Value::as_f64).unwrap_or(0.0)
}

/// The variant of `model` this board should run, or `None` when no variant
/// runs here.
///
/// Runtime first: only a variant whose `runtime` the board can run is a
/// candidate (a variant naming none runs anywhere), and an earlier runtime in
/// the board's preference order wins. An `rknn` variant built for one NPU
/// `platform` is a candidate only on that platform. NPU TOPS break the tie
/// within a runtime: the most demanding variant that fits the board, else the
/// least demanding one.
pub fn select_variant(
    model: &ModelInfo,
    runtimes: Option<&[&str]>,
    platform: Option<&str>,
    npu_tops: f64,
) -> Option<Map<String, Value>> {
    let rank = |v: &Map<String, Value>| -> Option<usize> {
        let rt = v.get("runtime").filter(|r| truthy(Some(r)));
        match (runtimes, rt) {
            (None, _) => Some(0),
            (Some(r), None) => Some(r.len()),
            (Some(r), Some(rt)) => {
                let rt = text_of(rt);
                r.iter().position(|x| *x == rt)
            }
        }
    };
    let ranked: Vec<(usize, &Map<String, Value>)> = model
        .variant_objects()
        .filter(|v| variant_fits_platform(v, platform))
        .filter_map(|v| rank(v).map(|r| (r, v)))
        .collect();
    let best = ranked.iter().map(|(r, _)| *r).min()?;
    let same: Vec<&Map<String, Value>> = ranked
        .into_iter()
        .filter(|(r, _)| *r == best)
        .map(|(_, v)| v)
        .collect();
    // The first of equals wins in both directions.
    let mut fitting: Option<&Map<String, Value>> = None;
    for v in same.iter().filter(|v| min_tops(v) <= npu_tops) {
        if fitting.is_none_or(|f| min_tops(v) > min_tops(f)) {
            fitting = Some(v);
        }
    }
    let pick = fitting.or_else(|| {
        let mut least: Option<&Map<String, Value>> = None;
        for v in &same {
            if least.is_none_or(|l| min_tops(v) < min_tops(l)) {
                least = Some(v);
            }
        }
        least
    })?;
    Some(pick.clone())
}

/// The model `board_match` family of a board identifier (`raspberrypi-5`,
/// `rk3588`, `orin`, `cpu` or `generic`), substring-matched and
/// case-insensitive so a SoC string, a board slug or a display name all
/// resolve.
///
/// The RK3588 family covers its RK3582 sibling (the small RK356x NPU is not in
/// it). The A733 (Radxa Cubie A7S/A7Z) has an NPU with no backend here, so it
/// resolves to `cpu`, the CPU-ONNX token plugin catalogs declare for their
/// non-accelerator model; the bare `generic` default would match no declared
/// variant there.
pub fn board_family(board: Option<&str>) -> &'static str {
    let b = board.unwrap_or("").to_lowercase();
    let any = |keys: &[&str]| keys.iter().any(|k| b.contains(k));
    if any(&["orin", "tegra", "jetson"]) {
        "orin"
    } else if rknn_platform(&b) == Some("rk3588") {
        "rk3588"
    } else if any(&[
        "raspberrypi-5",
        "raspberry pi 5",
        "raspberrypi5",
        "bcm2712",
        "raspberry pi cm5",
        "raspberry pi compute module 5",
        "rpi-cm5",
    ]) {
        "raspberrypi-5"
    } else if any(&[
        "a733",
        "sun60i",
        "cubie-a7s",
        "cubie a7s",
        "cubie-a7z",
        "cubie a7z",
    ]) {
        "cpu"
    } else {
        "generic"
    }
}

/// Hex SHA-256 of a file, streamed.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// The auth header for a by-reference model fetch from `source`, keyed by its
/// host in `creds_path` (`model-registry-auth.json`): a token string is sent
/// as `Authorization: Bearer <token>` unless it already names a scheme, and an
/// object `{"header", "value"}` sends a custom header. A missing, unreadable
/// or unmatched file sends none. Tokens are never logged.
pub fn registry_auth_header(source: &str, creds_path: &Path) -> Option<(String, String)> {
    let url = reqwest::Url::parse(source).ok()?;
    let host = url.host_str().filter(|h| !h.is_empty())?.to_lowercase();
    let text = std::fs::read_to_string(creds_path).ok()?;
    let creds: Value = serde_json::from_str(&text).ok()?;
    match creds.get(&host)? {
        Value::String(token) if !token.is_empty() => {
            let lower = token.to_lowercase();
            let named = ["bearer ", "basic ", "token "]
                .iter()
                .any(|s| lower.starts_with(s));
            let value = if named {
                token.clone()
            } else {
                format!("Bearer {token}")
            };
            Some(("Authorization".to_string(), value))
        }
        Value::Object(entry) => {
            let value = entry.get("value").filter(|v| truthy(Some(v)))?;
            let header = entry
                .get("header")
                .filter(|h| truthy(Some(h)))
                .map(text_of)
                .unwrap_or_else(|| "Authorization".to_string());
            Some((header, text_of(value)))
        }
        _ => None,
    }
}
