//! Ground-station network uplink read routes.
//!
//! The ground-station profile exposes the uplink matrix (AP, Wi-Fi client,
//! ethernet, cellular modem, priority list, share-uplink toggle) under
//! `/api/v1/ground-station/network*` plus a cellular detail snapshot at
//! `/api/v1/ground-station/modem-status`. This module serves the exact-path
//! read views; the writes (the AP / ethernet / client-join / modem / priority /
//! share PUTs and the client DELETE) stay on the residual surface.
//!
//! Every route sits behind the shared ground-station gate
//! ([`crate::routes::gate`]): a drone gets
//! `404 {"detail":{"error":{"code":"E_PROFILE_MISMATCH"}}}`.
//!
//! On this native front the uplink loop runs in a sibling `ados-net` daemon, so
//! there is no in-process manager to call. Each leg is sourced from the durable
//! seams the front can read and degrades — never 500s — to a default shape:
//!
//! - **`GET /api/v1/ground-station/network`** — the aggregate uplink view. `ap`
//!   from the live hostapd state: `running` / `enabled` from
//!   `systemctl is-active ados-hostapd`, the SSID resolved the way the live
//!   hostapd manager resolves it (`ADOS-GS-<short device id>`, not the raw
//!   `ADOS-{device_id}` template), the channel + interface from config (defaults
//!   `6` / `wlan0`), the `192.168.4.1` gateway + the associated station MACs
//!   (`iw dev <iface> station dump`) while running. `wifi_client` from the `ados-net` Wi-Fi
//!   command socket's `wifi_status` op (+ the on-boot flag from the client config
//!   file), degrading to the all-default shape when the socket is unreachable.
//!   `ethernet` from the board's physical wired port, resolved by device class
//!   (`null` only when the board has none). `modem_4g` from the modem config file (enabled / apn
//!   / cap) with every connectivity leg `null` (this front has no modem-status
//!   seam) and the cumulative-usage legs overlaid from the store's most-recent
//!   `net.modem_usage` event. `active_uplink` from the store's most-recent
//!   `net.uplink_active` event (the daemon's selected uplink), else `null`.
//!   `priority` from the uplink priority file (the default chain when absent).
//!   `share_uplink` from the config flag.
//! - **`GET .../network/ethernet`** — `connection_name` from a read-only `nmcli`
//!   connection list (the active ethernet profile's name, else `null`) plus the
//!   wired port's live carrier, speed, address and gateway.
//! - **`GET .../network/client/scan`** — a fresh nearby-network scan run by the
//!   Wi-Fi command socket's `wifi_scan` op (see
//!   `ados_control_core::network_write::wifi_scan`).
//! - **`GET .../network/modem`** — the modem view (same leg as `modem_4g`).
//! - **`GET .../network/priority`** — the uplink priority list.
//! - **`GET .../modem-status`** — the cellular detail snapshot; the front has no
//!   `mmcli` polling seam, so it serves `modemmanager_not_installed` when
//!   ModemManager is absent and otherwise `{"present": null, "reason":
//!   "not_probed"}`: it never looked, so it claims neither a modem nor none.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use ados_control_core::state::AppState;

mod ap;
mod client_modem;
mod ethernet;

use ap::*;
pub(crate) use client_modem::modem_view;
pub use client_modem::ModemView;
use client_modem::*;
pub use ethernet::get_network_ethernet;
pub use ethernet::nmcli_connections;
use ethernet::*;

// ---------------------------------------------------------------------------
// Profile gate.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Path seams: the run-dir socket + the etc-dir config files.
// ---------------------------------------------------------------------------

/// The native `ados-net` Wi-Fi command socket (`/run/ados/wifi-cmd.sock`), which
/// answers the `wifi_status` op with the live station status.
fn wifi_cmd_sock() -> PathBuf {
    ados_protocol::paths::run_path("wifi-cmd")
}

/// The persisted uplink priority list (`/etc/ados/ground-station-uplink.json`).
fn gs_uplink_json() -> PathBuf {
    ados_protocol::paths::etc_dir().join("ground-station-uplink.json")
}

/// The persisted modem config (`/etc/ados/ground-station-modem.json`): apn,
/// cap_gb, enabled. The view's stable config legs.
fn gs_modem_json() -> PathBuf {
    ados_protocol::paths::etc_dir().join("ground-station-modem.json")
}

/// The persisted Wi-Fi client config (`/etc/ados/ground-station-wifi-client.json`):
/// the `enabled_on_boot` flag the client view carries.
fn gs_wifi_client_json() -> PathBuf {
    ados_protocol::paths::etc_dir().join("ground-station-wifi-client.json")
}

/// The default uplink priority chain, returned when the priority file is absent /
/// unparseable / carries an empty or non-string list.
const DEFAULT_PRIORITY: [&str; 4] = ["eth0", "wlan0_client", "wwan0", "usb0"];

/// The hostapd systemd unit the live AP runs as. `systemctl is-active` on this
/// unit is the front's `running` source, matching the hostapd manager's
/// `_HOSTAPD_UNIT`.
const HOSTAPD_UNIT: &str = "ados-hostapd.service";

/// Last-resort AP interface name, used only when resolution finds nothing.
///
/// Not a default in any meaningful sense: interface names are not stable, and
/// this one has been measured naming the flight radio on one boot in three.
/// Anything reported to an operator resolves by driver first.
const AP_IFACE: &str = "wlan0";

/// The AP gateway address the hostapd manager assigns to the AP interface
/// (`_AP_ADDR`), reported as the AP `gateway` while the AP is running.
const AP_GATEWAY_IP: &str = "192.168.4.1";

/// The AP owner's default channel (`ados-net`'s hostapd manager uses `6` when
/// `network.hotspot.channel` is absent), so the AP channel is always an
/// integer, never null.
const AP_DEFAULT_CHANNEL: i64 = 6;

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/network — aggregate uplink view.
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/network` → the aggregate uplink view.
///
/// 404s with the profile-mismatch body on a drone. Otherwise composes the six
/// uplink legs from the durable seams (config, the Wi-Fi command socket, and the
/// store), so the route is guaranteed-200 on a ground station. Config fields come
/// from the effective config (schema defaults overlaid with `config.yaml`); a
/// malformed config adds `configError` and nulls every config-derived field
/// rather than reporting defaults the node is not running.
pub async fn get_ground_station_network(
    State(state): State<AppState>,
) -> Json<GroundStationNetwork> {
    let loaded = load_network_config(&state.paths.config);
    let cfg = loaded.as_ref().cloned().unwrap_or_else(|_| json!({}));
    let active_uplink = active_uplink_from(
        &state.paths.run_dir.join("uplink-active"),
        latest_uplink_active(&state).await,
    );
    let mut body = GroundStationNetwork {
        active_uplink,
        ap: ap_view(&cfg).await,
        config_error: None,
        ethernet: ethernet_view().await,
        modem_4g: modem_view(&state).await,
        priority: priority_list(),
        share_uplink: Some(share_uplink_flag(&cfg)),
        wifi_client: wifi_client_view().await,
    };
    if let Err(e) = loaded {
        mark_config_error(&mut body, e);
    }
    Json(body)
}

/// `GET /network`: the aggregate uplink view. The per-uplink legs are the
/// probe and daemon views of each link.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GroundStationNetwork {
    /// The selected uplink interface; `null` when there is none or it is
    /// unknown.
    pub active_uplink: Value,
    /// The AP view; its config-derived fields are `null` beside `configError`.
    pub ap: ApView,
    /// The config load fault; present only when `config.yaml` is malformed.
    #[serde(rename = "configError", skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// The wired port view; `null` when the board has none.
    pub ethernet: Option<EthernetLeg>,
    pub modem_4g: ModemView,
    pub priority: Vec<String>,
    /// Absent when the config cannot be loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_uplink: Option<bool>,
    pub wifi_client: WifiClientLeg,
}

/// JSON pointer of the AP slice the view projects.
const HOTSPOT_POINTER: &str = "/network/hotspot";
/// JSON pointer of the uplink-sharing flag the view projects.
const SHARE_UPLINK_POINTER: &str = "/ground_station/share_uplink";

/// The `network.hotspot` fields the AP view reports, typed so a wrong-typed
/// value is a load error rather than a silent fall back to the default.
#[derive(Debug, Deserialize, Serialize)]
struct HotspotSection {
    ssid: String,
    channel: u8,
    interface: String,
}

impl Default for HotspotSection {
    fn default() -> Self {
        Self {
            ssid: "ADOS-{device_id}".to_string(),
            channel: 6,
            interface: String::new(),
        }
    }
}

/// The effective config the view reads, after checking that the slices it
/// projects deserialize into their types. Any failure is the `configError`.
fn load_network_config(path: &Path) -> Result<Value, String> {
    let cfg = ados_config::schema::effective(path)?;
    ados_config::schema::load_slice::<HotspotSection>(path, HOTSPOT_POINTER)?;
    ados_config::schema::load_slice::<bool>(path, SHARE_UPLINK_POINTER)?;
    Ok(cfg)
}

/// Replace every config-derived field of the network view with `null` and name
/// the load fault in `configError`. The live legs (running state, clients,
/// uplinks) stay as probed.
fn mark_config_error(body: &mut GroundStationNetwork, error: String) {
    body.ap.ssid = None;
    body.ap.channel = None;
    body.ap.interface = None;
    body.share_uplink = None;
    body.config_error = Some(error);
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/network/client/scan — nearby-network scan.
// ---------------------------------------------------------------------------

/// `GET .../network/client/scan` → `{"networks": [...]}`. 404s on a drone.
///
/// The scan runs in the daemon that owns the station radio (the `wifi_scan`
/// op), never here: driving the radio from this process would race the
/// daemon's joins, and on a ground station the same radio may be the AP
/// carrying the operator's own session. An unreachable daemon is a 503
/// `E_SCAN_UNAVAILABLE`, never an empty list that claims a scan ran.
pub async fn get_network_client_scan() -> Response {
    let result = ados_control_core::network_write::wifi_scan().await;
    ados_control_core::network_write::wifi_scan_response(result)
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/network/modem — modem view.
// ---------------------------------------------------------------------------

/// `GET .../network/modem` → the modem status + usage + configured cap. 404s on
/// a drone. Shares the `modem_view` leg the aggregate view uses.
pub async fn get_network_modem(State(state): State<AppState>) -> Json<ModemView> {
    Json(modem_view(&state).await)
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/network/priority — uplink priority list.
// ---------------------------------------------------------------------------

/// `GET /network/priority`: the uplink priority chain, first preferred.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct UplinkPriority {
    pub priority: Vec<String>,
}

/// `GET .../network/priority` → the current uplink priority list. 404s on a
/// drone. Reads the priority file, falling back to the default chain.
pub async fn get_network_priority() -> Json<UplinkPriority> {
    Json(UplinkPriority {
        priority: priority_list(),
    })
}

/// The uplink priority list from `ground-station-uplink.json`, or the default chain
/// when the file is absent / unparseable / carries an empty or non-string list.
fn priority_list() -> Vec<String> {
    let default = || DEFAULT_PRIORITY.iter().map(|s| s.to_string()).collect();
    let Some(obj) = ados_control_core::sidecar::read_object(&gs_uplink_json()) else {
        return default();
    };
    let Some(arr) = obj.get("priority").and_then(Value::as_array) else {
        return default();
    };
    // A list of all-strings with at least one entry is honoured; anything else
    // (empty, or a non-string member) falls back to the default chain.
    let names: Option<Vec<String>> = arr.iter().map(|v| v.as_str().map(str::to_owned)).collect();
    match names {
        Some(names) if !names.is_empty() => names,
        _ => default(),
    }
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/modem-status — cellular detail snapshot.
// ---------------------------------------------------------------------------

/// `GET .../modem-status` → the cellular detail snapshot. 404s on a drone.
///
/// The modem snapshot comes from `mmcli`. Its FIRST branch — the
/// one a box without ModemManager hits — returns
/// `{"present": false, "reason": "modemmanager_not_installed"}` when `mmcli` is
/// not on PATH. The front reproduces exactly that gate (a `which mmcli` probe)
/// and serves that shape when ModemManager is absent. When `mmcli` IS present
/// the front has no `mmcli` polling seam and never looks for a modem, so it
/// answers `present: null` with `reason: "not_probed"` rather than claiming
/// either a modem or none.
pub async fn get_modem_status() -> Json<ModemStatus> {
    // The `which mmcli` gate: exiting zero means present. An absent
    // `which` / any spawn error / a timeout all read as ModemManager absent.
    Json(modem_status_body(
        ados_control_core::probe::on_path("mmcli").await,
    ))
}

/// `GET /modem-status`: whether a modem is present (`null`: not probed) and
/// why.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ModemStatus {
    pub present: Option<bool>,
    /// `not_probed` or `modemmanager_not_installed`.
    pub reason: &'static str,
}

/// The modem-status body for a box where `mmcli` is (or is not) on PATH.
fn modem_status_body(mmcli_present: bool) -> ModemStatus {
    if mmcli_present {
        ModemStatus {
            present: None,
            reason: "not_probed",
        }
    } else {
        ModemStatus {
            present: Some(false),
            reason: "modemmanager_not_installed",
        }
    }
}

// ---------------------------------------------------------------------------
// Wi-Fi command socket seam: the `wifi_status` op.
// ---------------------------------------------------------------------------

/// Query the `ados-net` Wi-Fi command socket for the live station status. Sends
/// the one-line `{"op":"wifi_status"}` request and reads the one-line reply,
/// returning the reply object when `ok` is true, else `None`. An unreachable
/// socket / a malformed reply / `ok:false` all yield `None`, so the caller
/// degrades to the manager-absent default shape. Mirrors the framing the radio /
/// Wi-Fi command sockets use (one newline-terminated JSON each way).
pub async fn wifi_status(sock: &std::path::Path) -> Option<Map<String, Value>> {
    let request = json!({"op": "wifi_status"});
    let reply =
        ados_control_core::ipc::cmd::roundtrip(sock, &request, ados_control_core::ipc::cmd::QUICK)
            .await
            .ok()?;
    let obj = reply.as_object()?;
    if obj.get("ok").map(json_truthy) != Some(true) {
        return None;
    }
    Some(obj.clone())
}

// ---------------------------------------------------------------------------
// Store seams: net.uplink_active + net.modem_usage events.
// ---------------------------------------------------------------------------

/// The store's most-recent `active_uplink` value (the daemon's selected uplink), or
/// `None` when the store is unreachable / has no such event / the body omits the field.
/// A present body with a null `active_uplink` (the daemon emitting "no viable uplink")
/// yields `Some(Value::Null)`, so a store-first reader learns "no uplink" without a
/// separate probe.
async fn latest_uplink_active(state: &AppState) -> Option<Value> {
    let detail = state.logd.latest_event_detail("net.uplink_active").await?;
    detail.get("active_uplink").cloned()
}

/// The active uplink interface: the uplink router's live sentinel first (the
/// same source `/status` reads, so both surfaces name one lane), else the
/// store's last event, else null. The store is off by default, so without the
/// sentinel read a live Ethernet uplink read as none.
fn active_uplink_from(flag: &Path, store: Option<Value>) -> Value {
    #[derive(serde::Deserialize)]
    struct Flag {
        active_uplink: String,
    }
    std::fs::read_to_string(flag)
        .ok()
        .and_then(|text| serde_json::from_str::<Flag>(&text).ok())
        .map(|f| f.active_uplink.trim().to_string())
        .filter(|name| !name.is_empty())
        .map(Value::String)
        .or(store)
        .unwrap_or(Value::Null)
}

/// The store's most-recent modem cumulative-usage block, or `None` when the store is
/// unreachable / holds no such event.
async fn latest_modem_usage(state: &AppState) -> Option<Map<String, Value>> {
    state.logd.latest_event_detail("net.modem_usage").await
}

// ---------------------------------------------------------------------------
// Config + file helpers.
// ---------------------------------------------------------------------------

/// The `ground_station.share_uplink` flag from the agent config, defaulting to `false`
/// when the section / field is absent. Any read failure reads the same way.
fn share_uplink_flag(cfg: &Value) -> bool {
    cfg.get("ground_station")
        .filter(|v| v.is_object())
        .and_then(|gs| gs.get("share_uplink"))
        .map(json_truthy)
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Small shared helpers.
// ---------------------------------------------------------------------------

/// JSON truthiness over a value: `null`/`false`/`0`/`0.0`/`""`/
/// `[]`/`{}` are falsey, everything else truthy. Mirrors the `bool(...)` coercion
/// the config flag reads use.
pub fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Coerce a JSON number value to `f64`, accepting an integer or float. `None`
/// for a non-number.
fn json_to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Coerce a JSON number value to `i64`, accepting an integer or a float (a float
/// truncates toward zero). `None` for a non-number.
fn json_to_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        _ => None,
    }
}

/// Round to two decimal places, the precision the `percent` leg carries.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests;
