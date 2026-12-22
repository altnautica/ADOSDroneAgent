//! The `GET /api/v1/diagnostics` wire types.

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

/// `GET /api/v1/diagnostics`: the composite triage snapshot.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsSnapshot {
    pub agent: DiagnosticsAgent,
    pub board: DiagnosticsBoard,
    pub system: DiagnosticsSystem,
    pub network: DiagnosticsNetwork,
    pub device: DiagnosticsDevice,
    pub logs: DiagnosticsLogs,
}

/// The agent identity and this daemon's process metrics.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsAgent {
    pub version: String,
    pub uptime_seconds: f64,
    /// Always null: a one-shot read has no prior sample to diff.
    pub process_cpu_percent: Option<f64>,
    /// RSS in MB, one decimal; null when `/proc/self/statm` is unreadable.
    pub process_memory_mb: Option<f64>,
}

/// The HAL board summary, each field at its default when the sidecar is absent.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsBoard {
    pub name: String,
    pub soc: String,
    pub arch: String,
    pub ram_total_mb: i64,
}

/// CPU / RAM / disk / temperature / load average; null where unmeasured.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsSystem {
    pub cpu_percent: Option<f64>,
    pub memory_used_mb: Option<i64>,
    pub memory_total_mb: Option<i64>,
    pub disk_used_gb: Option<f64>,
    pub disk_total_gb: Option<f64>,
    pub temp_c: Option<f64>,
    /// The 1/5/15-minute load average; null when unreadable.
    #[schemars(with = "Option<Vec<f64>>")]
    pub load_avg: Value,
}

/// The primary IPv4 and the MACs of the wired port and the Wi-Fi adapter.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsNetwork {
    pub ip: Option<String>,
    pub mac_wired: Option<String>,
    pub mac_wifi: Option<String>,
}

/// The node's resolved device id, `"--"` when unprovisioned.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsDevice {
    pub device_id: String,
}

/// The recent agent log lines.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiagnosticsLogs {
    /// Oldest first; null when the store cannot be read.
    #[schemars(with = "Option<Vec<String>>")]
    pub agent: Value,
}
