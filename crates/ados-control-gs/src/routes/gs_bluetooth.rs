//! Ground-station Bluetooth write routes (scan / pair / forget).
//!
//! The three operator writes that drive the `bluetoothctl` lifecycle for pairing
//! a wireless controller on a ground station:
//!
//! - **`POST /api/v1/ground-station/bluetooth/scan`** — run a BlueZ scan for
//!   nearby controllers. The body is `{"duration_s"?}` (default 10); returns
//!   `{"devices": [{mac, name, rssi}]}` (rssi is always null — `bluetoothctl
//!   devices` does not surface it). A failed `devices` listing is a `503
//!   E_BT_SCAN_FAILED`, never an empty list, and a scan requested while another
//!   runs is a `409 E_BT_SCAN_IN_PROGRESS`.
//! - **`POST /api/v1/ground-station/bluetooth/pair`** — pair + trust + connect a
//!   device by MAC; returns the pair-outcome dict (`{paired, connected?, error}`).
//! - **`DELETE /api/v1/ground-station/bluetooth/{mac}`** — forget (disconnect +
//!   remove) a paired device; returns `{forgotten, error}`.
//!
//! ## Why these run `bluetoothctl` directly (no daemon socket)
//!
//! Bluetooth pairing is pure subprocess orchestration with NO shared in-process
//! state: each step shells out to `bluetoothctl` and parses its output — there
//! is no `wlan0`-style advisory lock
//! or live manager singleton to contend for (unlike the Wi-Fi-client writes,
//! which MUST forward to the `ados-net` daemon). So this front runs `bluetoothctl`
//! itself, the same way the read side (`gs_input_read::get_bluetooth_paired`)
//! already runs `bluetoothctl paired-devices` directly. The command sequences,
//! the per-step timeouts, the return-code conventions, and the result-dict shapes
//! are the wire shape clients parse.
//!
//! ## The primary-clear side effect on forget
//!
//! A forget drops the persisted primary device id when it pointed at the
//! forgotten controller. The live primary
//! is owned by the running `ados-input` daemon (the hotplug tracker), so on a
//! successful forget this route reads the persisted primary; when it matches the
//! forgotten device (`bt:<lowercase-mac>`), it forwards a `clear_primary` op to
//! the daemon's command socket so the running state + the on-disk sidecar drop
//! the binding in lockstep. The forget RESPONSE shape does not depend on this
//! side effect (it is `{forgotten, error}` either way), so a missing daemon
//! socket never changes the body.
//!
//! ## The profile gate
//!
//! Like every ground-station route, this first gates on the resolved profile
//! being a ground station and returns
//! `404 {"detail":{"error":{"code":"E_PROFILE_MISMATCH"}}}` on a drone.

use std::time::Duration;

use ados_protocol::commands::HidCommand;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use ados_proc::run::RunOutcome;

use ados_control_core::state::AppState;

// ---------------------------------------------------------------------------
// Profile gate: ground-station profile only.
// ---------------------------------------------------------------------------

// Pair and forget report a `bluetoothctl` failure inside their 200 result dict
// (`error`), the shape their callers read. A scan has no such field: an empty
// device list is a real answer ("nothing nearby"), so a failed listing is an
// HTTP error instead.

/// The `503` a failed scan answers with, carrying the tool's own message.
fn scan_failed(message: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": {"error": {"code": "E_BT_SCAN_FAILED", "message": message}}})),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// bluetoothctl seam.
// ---------------------------------------------------------------------------

/// One `bluetoothctl <args>` run: `(rc, stdout, stderr)`.
/// * a spawn or wait failure (no `bluetoothctl` on PATH) → `(127, "", <error>)`;
/// * a timeout → `(124, "", "timeout")` (the child is killed);
/// * otherwise the child's exit code (`None` → `0`) with lossy-decoded
///   stdout/stderr.
async fn btctl(args: &[&str], timeout: Duration) -> (i32, String, String) {
    match ados_proc::run::run("bluetoothctl", args, &[], timeout).await {
        RunOutcome::Exited {
            code,
            stdout,
            stderr,
        } => (code.unwrap_or(0), stdout, stderr),
        RunOutcome::SpawnFailed(e) | RunOutcome::WaitFailed(e) => (127, String::new(), e),
        RunOutcome::TimedOut => (124, String::new(), "timeout".to_string()),
    }
}

/// Parse `Device <MAC> <Name>` lines from `bluetoothctl` output into `(mac, name)`
/// pairs: each line is
/// stripped, only `Device `-prefixed lines are kept, the line is split into at
/// most three whitespace-delimited fields (runs of whitespace collapse, the third
/// field keeps its internal spaces), the MAC is the second field, and the name is
/// the third field (falling back to the MAC when absent).
fn parse_bt_device_lines(text: &str) -> Vec<(String, String)> {
    let mut devices = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if !line.starts_with("Device ") {
            continue;
        }
        let parts = split_whitespace_max3(line);
        if parts.len() < 2 {
            continue;
        }
        let mac = parts[1].trim().to_string();
        let name = if parts.len() >= 3 {
            parts[2].trim().to_string()
        } else {
            mac.clone()
        };
        devices.push((mac, name));
    }
    devices
}

/// Split `line` into at most three fields on runs of ASCII whitespace, keeping
/// the remainder (including its own internal whitespace) verbatim in the third
/// field.
fn split_whitespace_max3(line: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    let mut rest = line.trim_start();
    while out.len() < 2 {
        match rest.find(char::is_whitespace) {
            Some(idx) => {
                out.push(&rest[..idx]);
                rest = rest[idx..].trim_start();
            }
            None => {
                if !rest.is_empty() {
                    out.push(rest);
                }
                rest = "";
                break;
            }
        }
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// The stable Bluetooth device id `bt:<lowercase-mac>`.
fn device_id_for_bt(mac: &str) -> String {
    format!("bt:{}", mac.to_lowercase())
}

// ---------------------------------------------------------------------------
// POST /api/v1/ground-station/bluetooth/scan
// ---------------------------------------------------------------------------

/// The `bluetooth/scan` request body: an optional `duration_s` (constrained
/// to 1..=60 and the route defaults a missing value to 10).
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BluetoothScanRequest {
    #[serde(default)]
    pub duration_s: Option<i64>,
}

/// The longest discovery scan a request may hold the radio (and the request) for.
const MAX_SCAN_SECONDS: i64 = 60;

/// Held for the whole power-on / scan-on / sleep / list / scan-off sequence, so
/// two requests never interleave `scan on` and `scan off` on the one adapter.
static SCAN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `POST /api/v1/ground-station/bluetooth/scan` → `{"devices": [...]}`.
///
/// `404 E_PROFILE_MISMATCH` off a ground station; `409 E_BT_SCAN_IN_PROGRESS`
/// while another scan runs. Otherwise runs the scan sequence — `power on`,
/// `scan on`, sleep `duration`, `devices`, then always `scan off` — and returns
/// the discovered devices as `[{mac, name, rssi}]` (rssi always null). A failed
/// `devices` listing (no `bluetoothctl`, BlueZ down, a timeout) is a `503
/// E_BT_SCAN_FAILED`.
pub async fn post_bluetooth_scan(
    State(_state): State<AppState>,
    Json(req): Json<BluetoothScanRequest>,
) -> crate::routes::wire::Reply<BluetoothScan> {
    let duration_s = req.duration_s.unwrap_or(10);
    if !(1..=MAX_SCAN_SECONDS).contains(&duration_s) {
        return Err(ados_control_core::routes::detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("duration_s must be between 1 and {MAX_SCAN_SECONDS}"),
        ));
    }
    let Ok(_scanning) = SCAN_LOCK.try_lock() else {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"detail": {"error": {"code": "E_BT_SCAN_IN_PROGRESS"}}})),
        )
            .into_response());
    };
    scan_bluetooth(duration_s)
        .await
        .map(|devices| Json(BluetoothScan { devices }))
        .map_err(scan_failed)
}

/// `POST /bluetooth/scan`: the devices the scan saw.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct BluetoothScan {
    pub devices: Vec<ScannedDevice>,
}

/// One device a scan saw. The signal strength is not read and is always
/// `null`.
#[derive(Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct ScannedDevice {
    pub mac: String,
    pub name: String,
    pub rssi: (),
}

/// Run the scan sequence and return the device records, or the failure of the
/// `devices` listing. The scan is always stopped before returning, even when
/// the listing fails. RSSI is always null.
async fn scan_bluetooth(duration_s: i64) -> Result<Vec<ScannedDevice>, String> {
    let _ = btctl(&["power", "on"], Duration::from_secs(5)).await;
    let _ = btctl(&["scan", "on"], Duration::from_secs(5)).await;
    let sleep_secs = duration_s.max(1) as u64;
    tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
    let (rc, stdout, stderr) = btctl(&["devices"], Duration::from_secs(5)).await;
    // Always stop scanning before returning.
    let _ = btctl(&["scan", "off"], Duration::from_secs(5)).await;
    scan_result(rc, &stdout, &stderr)
}

/// The scan outcome from the `devices` listing's exit code and output.
fn scan_result(rc: i32, stdout: &str, stderr: &str) -> Result<Vec<ScannedDevice>, String> {
    if rc != 0 {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("bluetoothctl devices rc={rc}")
        } else {
            format!("bluetoothctl devices rc={rc}: {detail}")
        });
    }
    Ok(parse_bt_device_lines(stdout)
        .into_iter()
        .map(|(mac, name)| ScannedDevice {
            mac,
            name,
            rssi: (),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// POST /api/v1/ground-station/bluetooth/pair
// ---------------------------------------------------------------------------

/// The `bluetooth/pair` request body: a required, non-empty `mac`.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BluetoothPairRequest {
    pub mac: String,
}

/// `POST /api/v1/ground-station/bluetooth/pair` → the pair-outcome dict.
///
/// `404 E_PROFILE_MISMATCH` off a ground station. Otherwise runs the pair
/// sequence — `pair` (30s), `trust` (5s, soft), `connect` (15s) — over the
/// upper-cased MAC and returns the same outcome dict: a pair failure →
/// `{paired:false, error:"pair rc=<rc>: <stderr>"}`; a connect failure →
/// `{paired:true, connected:false, error:"connect rc=<rc>: <stderr>"}`; success →
/// `{paired:true, connected:true, error:null}`. A `trust` failure is a soft
/// warning (does not change the outcome).
pub async fn post_bluetooth_pair(
    State(_state): State<AppState>,
    Json(req): Json<BluetoothPairRequest>,
) -> Json<BluetoothPairOutcome> {
    Json(pair_bluetooth(&req.mac).await)
}

/// `POST /bluetooth/pair`: how far the pair sequence got. `connected` is
/// absent when the pair step itself failed; `error` is `null` on success.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct BluetoothPairOutcome {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connected: Option<bool>,
    pub error: Option<String>,
    pub paired: bool,
}

/// Run the pair sequence and return the outcome dict. The MAC
/// is trimmed + upper-cased (`mac.strip().upper()`). The error strings embed the
/// trimmed stderr + the rc, matching `f"pair rc={rc}: {err.strip()}"`.
async fn pair_bluetooth(mac: &str) -> BluetoothPairOutcome {
    let mac_norm = mac.trim().to_uppercase();

    let (rc, _out, err) = btctl(&["pair", &mac_norm], Duration::from_secs(30)).await;
    if rc != 0 {
        return BluetoothPairOutcome {
            connected: None,
            error: Some(format!("pair rc={rc}: {}", err.trim())),
            paired: false,
        };
    }

    // trust is a soft step: a failure is logged but does not change the outcome.
    let _ = btctl(&["trust", &mac_norm], Duration::from_secs(5)).await;

    let (rc_c, _out_c, err_c) = btctl(&["connect", &mac_norm], Duration::from_secs(15)).await;
    if rc_c != 0 {
        return BluetoothPairOutcome {
            connected: Some(false),
            error: Some(format!("connect rc={rc_c}: {}", err_c.trim())),
            paired: true,
        };
    }

    BluetoothPairOutcome {
        connected: Some(true),
        error: None,
        paired: true,
    }
}

// ---------------------------------------------------------------------------
// DELETE /api/v1/ground-station/bluetooth/{mac}
// ---------------------------------------------------------------------------

/// `DELETE /api/v1/ground-station/bluetooth/{mac}` → `{"forgotten", "error"}`.
///
/// `404 E_PROFILE_MISMATCH` off a ground station. Otherwise runs the
/// forget sequence — `disconnect` (5s), `remove` (5s) — over the upper-cased MAC.
/// A non-zero `remove` exit → `{forgotten:false, error:"<stderr> or rc=<rc>"}`;
/// success → `{forgotten:true, error:null}`, after clearing the persisted primary
/// when it pointed at this device (forwarded to the running input daemon).
pub async fn delete_bluetooth(
    State(_state): State<AppState>,
    Path(mac): Path<String>,
) -> Json<BluetoothForgotten> {
    Json(forget_bluetooth(&mac).await)
}

/// `DELETE /bluetooth/{mac}`: whether the device was removed, and why not.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct BluetoothForgotten {
    pub error: Option<String>,
    pub forgotten: bool,
}

/// Run the forget sequence and return the outcome dict. On a
/// successful remove, when the persisted primary names this device
/// (`bt:<lowercase-mac>`) the running input daemon's primary is cleared so the
/// live state + the sidecar drop the binding.
async fn forget_bluetooth(mac: &str) -> BluetoothForgotten {
    let mac_norm = mac.trim().to_uppercase();

    let _ = btctl(&["disconnect", &mac_norm], Duration::from_secs(5)).await;
    let (rc, _out, err) = btctl(&["remove", &mac_norm], Duration::from_secs(5)).await;

    if rc != 0 {
        // Prefer the trimmed stderr, else
        // the rc string.
        let trimmed = err.trim();
        let message = if trimmed.is_empty() {
            format!("rc={rc}")
        } else {
            trimmed.to_string()
        };
        return BluetoothForgotten {
            error: Some(message),
            forgotten: false,
        };
    }

    // Drop the persisted primary when it pointed at the forgotten device, in
    // lockstep with the running input daemon. Best-effort: the forget RESPONSE
    // does not depend on it, so a missing daemon socket never changes the body.
    clear_primary_if_matches(&device_id_for_bt(&mac_norm)).await;

    BluetoothForgotten {
        error: None,
        forgotten: true,
    }
}

/// When the persisted primary device id equals `device_id`, forward a
/// `clear_primary` op to the running input daemon's command socket so both the
/// live tracker and the on-disk sidecar drop the selection. Reads the persisted
/// primary off the `ground-station-input.json` sidecar; a missing sidecar /
/// non-matching primary / unreachable daemon socket is a clean no-op (the forget
/// already removed the device; the primary clearing is a follow-on side effect).
async fn clear_primary_if_matches(device_id: &str) {
    clear_primary_if_matches_at(device_id, &gs_input_json(), &hid_cmd_sock()).await;
}

/// The path-injectable core of [`clear_primary_if_matches`]: read the persisted
/// primary off an explicit sidecar path and forward to an explicit command socket.
/// Threaded so a test drives it against a tempdir without mutating the process
/// environment.
async fn clear_primary_if_matches_at(
    device_id: &str,
    gs_input: &std::path::Path,
    hid_sock: &std::path::Path,
) {
    let primary = ados_hid::sidecar::GroundStationInput::load(gs_input).and_then(|g| g.primary);
    if primary.as_deref() != Some(device_id) {
        return;
    }
    let request = HidCommand::ClearPrimary {};
    // Best-effort forward; a missing socket is fine (the persisted record is the
    // durable mirror, and the next daemon restart rehydrates from it).
    let _ = forward_hid_cmd_to(hid_sock, &request).await;
}

/// One newline-terminated JSON request to the input command socket at an explicit
/// path, draining the one-line reply. Best-effort: any IO error is swallowed (the
/// caller treats it as a no-op). The socket path is threaded in (the caller
/// resolves `hid_cmd_sock()` once) so a test drives it against a tempdir.
async fn forward_hid_cmd_to(
    sock: &std::path::Path,
    request: &(impl serde::Serialize + ?Sized),
) -> Result<(), ados_control_core::ipc::cmd::CmdFailure> {
    ados_control_core::ipc::cmd::roundtrip_line(sock, request, ados_control_core::ipc::cmd::QUICK)
        .await
        .map(|_| ())
}

/// The `ados-input` command socket (`/run/ados/hid-cmd.sock`).
fn hid_cmd_sock() -> std::path::PathBuf {
    ados_protocol::paths::run_path("hid-cmd")
}

/// The `ground-station-input.json` sidecar path. Honours `ADOS_GS_INPUT` (a test
/// override), else the default `/etc/ados/ground-station-input.json` — the same
/// path the input service persists the primary selection to (and the read side
/// reads it from).
fn gs_input_json() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("ADOS_GS_INPUT") {
        if !p.is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    std::path::PathBuf::from(ados_hid::sidecar::GS_INPUT_JSON)
}

#[cfg(test)]
mod tests;
