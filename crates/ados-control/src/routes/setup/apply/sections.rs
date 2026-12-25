//! The sections that change settings on this node: network, interface, operating
//! region and advanced. Each judges its own fields, writes only what differs and
//! says what it did; an absent field is left alone.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ados_control_core::ipc::cmd::{roundtrip_object, CmdFailure};
use ados_control_core::network_write::wifi_cmd_sock_in;
use ados_control_core::state::{AppState, NodePaths};
use ados_protocol::sidecar::write_atomic;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::routes::config_rw::{write_leaves, Leaf};
use crate::routes::setup::model::SetupActionResult;
use crate::routes::setup::{board, now_iso, Config};

/// `<what> not saved: <why>`.
fn not_saved(what: &str, reason: String) -> SetupActionResult {
    SetupActionResult::refused(format!("{what} not saved: {reason}"))
}

// ---------------------------------------------------------------------------
// Network.
// ---------------------------------------------------------------------------

/// Joining takes a scan, an association and a lease.
const JOIN_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Default, Deserialize, JsonSchema)]
pub struct NetworkApplyRequest {
    /// The Wi-Fi network to join, reported as its own `wifi` section.
    #[serde(default)]
    pub wifi_ssid: Option<String>,
    /// Never stored in the config and never answered back.
    #[serde(default)]
    pub wifi_password: Option<String>,
    #[serde(default)]
    pub hotspot_enabled: Option<bool>,
}

pub async fn network(
    paths: &NodePaths,
    config: &Config,
    request: &NetworkApplyRequest,
) -> SetupActionResult {
    if request
        .wifi_ssid
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return SetupActionResult::refused("The WiFi network name is empty.");
    }
    if request.wifi_password.is_some() && request.wifi_ssid.is_none() {
        return SetupActionResult::refused("A WiFi password needs the network name it belongs to.");
    }
    let hotspot = request
        .hotspot_enabled
        .filter(|on| *on != config.on("/network/hotspot/enabled"));
    let leaves: Vec<Leaf> = hotspot
        .map(|on| ("network.hotspot.enabled", Some(json!(on))))
        .into_iter()
        .collect();
    if let Err(reason) = write_leaves(&paths.config, leaves).await {
        return not_saved("Network settings", reason);
    }
    let fields: Vec<&str> = hotspot.map(|_| "hotspot_enabled").into_iter().collect();
    let message = if fields.is_empty() {
        "No network changes detected.".to_string()
    } else {
        format!(
            "Network updated ({}); applies on the next network service restart.",
            fields.join(", ")
        )
    };
    SetupActionResult::ok(message)
        .with("changed", !fields.is_empty())
        .with("fields", fields)
}

/// Join the network, through the daemon that owns the Wi-Fi station. A node
/// serving its access point on that adapter refuses: the operator turns it off
/// first.
pub async fn join_wifi(state: &AppState, request: &NetworkApplyRequest) -> SetupActionResult {
    let ssid = request.wifi_ssid.as_deref().unwrap_or("").trim();
    let password = request.wifi_password.as_deref().filter(|p| !p.is_empty());
    let command = json!({
        "op": "wifi_join",
        "ssid": ssid,
        "passphrase": password,
        "force": false,
    });
    let sock = wifi_cmd_sock_in(&state.paths.run_dir);
    let reply = match roundtrip_object(&sock, &command, JOIN_TIMEOUT).await {
        Ok(reply) => reply,
        Err(CmdFailure::Timeout) => {
            return SetupActionResult::refused(format!(
                "Joining {ssid} is taking longer than {} s; check the WiFi status before trying \
                 again.",
                JOIN_TIMEOUT.as_secs()
            ))
        }
        Err(CmdFailure::Unreachable | CmdFailure::BadReply) => {
            return SetupActionResult::refused(format!(
                "Could not join {ssid}: the network service did not answer."
            ))
        }
    };
    let is = |key: &str, want: bool| reply.get(key) == Some(&Value::Bool(want));
    if is("joined", true) && !is("ok", false) {
        let ip = reply.get("ip").cloned().unwrap_or(Value::Null);
        return SetupActionResult::ok(format!("Joined {ssid}."))
            .with("joined", true)
            .with("ip", ip);
    }
    let reason = reply
        .get("error")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
        .unwrap_or("the network service gave no reason");
    let why = match reason {
        "station_busy_ap_active" => "the WiFi adapter is running the access point",
        "station_locked" => "another process is using the WiFi adapter",
        "station_is_wfb_radio" => "the WiFi adapter is the long-range radio",
        "no_station_interface" => "no onboard WiFi adapter was found",
        other => other,
    };
    SetupActionResult::refused(format!("Could not join {ssid}: {why}.")).with("error", reason)
}

// ---------------------------------------------------------------------------
// Interface.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum Theme {
    Dark,
    Light,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct UiApplyRequest {
    /// The panel repaints in it at once.
    #[serde(default)]
    pub theme: Option<Theme>,
}

pub async fn ui(paths: &NodePaths, config: &Config, request: &UiApplyRequest) -> SetupActionResult {
    let current = config.text("/ui/theme");
    let theme = match request.theme {
        Some(Theme::Dark) => "dark",
        Some(Theme::Light) => "light",
        None => current,
    };
    let changed = theme != current;
    let leaves: Vec<Leaf> = changed
        .then(|| ("ui.theme", Some(json!(theme))))
        .into_iter()
        .collect();
    if let Err(reason) = write_leaves(&paths.config, leaves).await {
        return not_saved("UI settings", reason);
    }
    let (message, fields) = if changed {
        ("UI updated (theme).", vec!["theme"])
    } else {
        ("No UI changes detected.", vec![])
    };
    SetupActionResult::ok(message)
        .with("changed", changed)
        .with("fields", fields)
        .with("theme", theme)
}

// ---------------------------------------------------------------------------
// Operating region.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum RegulatoryMode {
    /// Transmit as the hardware allows; the operator answers for local rules.
    Unrestricted,
    /// Keep to one region's channels and power.
    Region,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct RegulatoryApplyRequest {
    /// A `region` alone means to pin it.
    #[serde(default)]
    pub mode: Option<RegulatoryMode>,
    /// The ISO 3166-1 alpha-2 country code.
    #[serde(default)]
    pub region: Option<String>,
}

pub async fn regulatory(
    paths: &NodePaths,
    config: &Config,
    request: &RegulatoryApplyRequest,
) -> SetupActionResult {
    let named = request
        .region
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_uppercase();
    let mode = match request.mode {
        Some(mode) => mode,
        None if !named.is_empty() => RegulatoryMode::Region,
        None => return SetupActionResult::ok("No region changes detected.").with("changed", false),
    };
    let (mode, region) = match mode {
        RegulatoryMode::Unrestricted => ("unrestricted", None),
        RegulatoryMode::Region if named.is_empty() => {
            return SetupActionResult::refused("region is required when pinning a region.")
        }
        RegulatoryMode::Region
            if named.len() != 2 || !named.bytes().all(|b| b.is_ascii_uppercase()) =>
        {
            return SetupActionResult::refused(format!(
                "region must be a 2-letter country code (e.g. US, DE, GB), got '{}'.",
                request.region.as_deref().unwrap_or("")
            ))
        }
        RegulatoryMode::Region => ("region", Some(named)),
    };
    let previous_mode = config.text("/network/regulatory/mode");
    let previous_region = config.get("/network/regulatory/region");
    let changed = previous_mode != mode || *previous_region != json!(region);
    if changed {
        // Who decided it and when: the config and the audit trail both say.
        let operator = match config.text("/agent/name") {
            "" => "operator",
            name => name,
        };
        let at = now_iso();
        let leaves = vec![
            ("network.regulatory.mode", Some(json!(mode))),
            ("network.regulatory.region", Some(json!(region))),
            ("network.regulatory.ack_operator", Some(json!(operator))),
            ("network.regulatory.ack_at", Some(json!(at))),
        ];
        if let Err(reason) = write_leaves(&paths.config, leaves).await {
            return not_saved("Operating region", reason);
        }
        audit(
            &paths.var_dir,
            "regulatory.posture_applied",
            json!({
                "mode": mode,
                "region": region,
                "previous_mode": previous_mode,
                "previous_region": previous_region,
                "ack_operator": operator,
                "ack_at": at,
                "restart_required": true,
            }),
        );
    }
    let mut message = match &region {
        None => "Operating region set to unrestricted.".to_string(),
        Some(region) => format!("Operating region pinned to {region}."),
    };
    if changed {
        // The radio reads the posture when it starts.
        message += " Restart the agent to apply.";
    }
    let mut result = SetupActionResult::ok(message)
        .with("changed", changed)
        .with("mode", mode)
        .with("region", region.unwrap_or_default());
    if changed {
        result = result.with("restart_required", true);
    }
    result
}

/// Append one operator decision to the audit trail, a JSON object per line. A
/// decision stands even when it cannot be recorded.
fn audit(var_dir: &Path, kind: &str, detail: Value) {
    use std::io::Write;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let record = json!({ "ts": ts, "kind": kind, "actor": "operator", "detail": detail });
    let append = || {
        std::fs::create_dir_all(var_dir)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(var_dir.join("audit.jsonl"))?;
        // One write per record keeps lines whole beside another writer.
        file.write_all(format!("{record}\n").as_bytes())
    };
    if let Err(error) = append() {
        tracing::warn!(kind, %error, "audit record not written");
    }
}

// ---------------------------------------------------------------------------
// Advanced.
// ---------------------------------------------------------------------------

const LOG_LEVELS: [&str; 5] = ["debug", "info", "warning", "error", "critical"];

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct AdvancedApplyRequest {
    /// The board profile to use whatever is detected; empty detects again.
    #[serde(default)]
    pub board_override: Option<String>,
    /// `debug`, `info`, `warning`, `error` or `critical`.
    #[serde(default)]
    pub log_level: Option<String>,
}

fn board_override_path(etc_dir: &Path) -> PathBuf {
    etc_dir.join("board_override")
}

/// The forced board, empty when none is.
pub fn read_board_override(etc_dir: &Path) -> String {
    std::fs::read_to_string(board_override_path(etc_dir))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Force `board`, or detect again when it is empty. The supervisor reads it at
/// its next start.
pub fn write_board_override(etc_dir: &Path, board: &str) -> std::io::Result<()> {
    let path = board_override_path(etc_dir);
    if board.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(etc_dir)?;
    write_atomic(&path, format!("{board}\n").as_bytes(), 0o644)
}

pub async fn advanced(
    paths: &NodePaths,
    config: &Config,
    request: &AdvancedApplyRequest,
) -> SetupActionResult {
    let level = request
        .log_level
        .as_deref()
        .map(|l| l.trim().to_lowercase());
    if level.as_deref().is_some_and(|l| !LOG_LEVELS.contains(&l)) {
        return SetupActionResult::refused(format!(
            "log_level must be one of {}.",
            LOG_LEVELS.join(", ")
        ));
    }
    let board = request.board_override.as_deref().map(str::trim);
    if let Some(board) = board.filter(|b| !b.is_empty()) {
        // One that names no profile would leave detection as it was while
        // reporting success.
        if !board::known_profiles().any(|known| known == board) {
            let known: Vec<&str> = board::known_profiles().collect();
            return SetupActionResult::refused(format!(
                "board_override must name a board profile: {}.",
                known.join(", ")
            ));
        }
    }
    let mut fields = Vec::new();
    let mut notes = Vec::new();
    if let Some(level) = &level {
        let same = config.text("/logging/level").eq_ignore_ascii_case(level);
        let leaves: Vec<Leaf> = (!same)
            .then(|| ("logging.level", Some(json!(level))))
            .into_iter()
            .collect();
        if let Err(reason) = write_leaves(&paths.config, leaves).await {
            return not_saved("Log level", reason);
        }
        fields.push("log_level");
        notes.push(format!(
            "log level set to {level} (applies on service restart)"
        ));
    }
    if let Some(board) = board {
        if let Err(e) = write_board_override(&paths.etc_dir, board) {
            return SetupActionResult::refused(format!("Could not write board override: {e}"));
        }
        fields.push("board_override");
        notes.push(if board.is_empty() {
            "board override cleared".to_string()
        } else {
            format!("board override set to {board}")
        });
    }
    let message = if notes.is_empty() {
        "No advanced changes detected.".to_string()
    } else {
        format!("Advanced updated: {}.", notes.join("; "))
    };
    SetupActionResult::ok(message)
        .with("changed", !fields.is_empty())
        .with("fields", fields)
}
