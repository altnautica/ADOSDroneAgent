//! The Wi-Fi client and cellular modem legs of the aggregate network view.

use super::*;

/// The Wi-Fi client leg. Reads the live station status from the `ados-net`
/// command socket's `wifi_status` op and the `enabled_on_boot` flag from the
/// client config file, reshaping to the `_wifi_client_view` shape
/// `{enabled_on_boot, connected, ssid, signal, ip}`. An unreachable socket
/// degrades to the full default shape.
pub(super) async fn wifi_client_view() -> WifiClientLeg {
    let status = wifi_status(&wifi_cmd_sock()).await;
    let enabled_on_boot = ados_control_core::sidecar::read_object(&gs_wifi_client_json())
        .and_then(|m| m.get("enabled_on_boot").map(json_truthy))
        .unwrap_or(false);
    wifi_client_view_compose(status.as_ref(), enabled_on_boot)
}

/// The Wi-Fi client leg of the aggregate network view. The live legs are the
/// net daemon's station status, passed through; each is `null` when the daemon
/// did not report it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WifiClientLeg {
    /// `null` when the station state is unknown.
    pub connected: Option<bool>,
    pub enabled_on_boot: bool,
    pub ip: Value,
    pub signal: Value,
    pub ssid: Value,
}

/// Compose the Wi-Fi client leg. `enabled_on_boot` is a config fact and is
/// always reported. The live legs come from the net daemon's status reply; when
/// the daemon did not answer, or its reply omits `connected`, the station state
/// is unknown and reads `null`, never a fabricated "disconnected".
pub(super) fn wifi_client_view_compose(
    status: Option<&Map<String, Value>>,
    enabled_on_boot: bool,
) -> WifiClientLeg {
    let field = |k: &str| {
        status
            .and_then(|s| s.get(k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    WifiClientLeg {
        connected: status.and_then(|s| s.get("connected")).map(json_truthy),
        enabled_on_boot,
        ip: field("ip"),
        signal: field("signal"),
        ssid: field("ssid"),
    }
}

/// The modem leg of the aggregate view (also the `GET .../network/modem` body).
///
/// Two kinds of field, kept distinct:
///
/// - **Configured** (`enabled`, `apn`, `cap_mb`) — read from the modem config
///   file. A real answer even when no modem is attached, because it describes
///   what the operator asked for, not what the hardware is doing.
/// - **Measured** (`connected`, `iface`, `ip`, `signal_quality`, `technology`,
///   `operator`, `state`, `data_used_mb`, `percent`) — `null` unless something
///   reported them. The front has no `mmcli` polling seam, so the connectivity
///   legs are always `null` here; the usage legs come from the store's
///   most-recent `net.modem_usage` event when it has one.
///
/// They used to be run together: `connected:false`, `iface:"wwan0"`,
/// `signal_quality:-1`, `technology:"unknown"`, `operator:""`,
/// `state:"disconnected"` and `data_used_mb:0` were emitted unconditionally, as
/// the values a live `ModemManager.status()` returns when it has looked and found
/// no modem. This front never looked. So a working modem read as disconnected
/// with a named interface and a zero data allowance consumed — and
/// `signal_quality: -1` is the textbook absent-data-as-plausible-measurement
/// sentinel the GCS then renders on a bar meter.
///
/// Shared with the `PUT .../network/modem` write route, which returns the same
/// `_modem_view()` body after persisting the config sidecar, so the PUT response
/// is the GET response over the freshly-persisted config.
pub(crate) async fn modem_view(state: &AppState) -> ModemView {
    let cfg = ados_control_core::sidecar::read_object(&gs_modem_json()).unwrap_or_default();
    modem_body(&cfg, latest_modem_usage(state).await.as_ref())
}

/// The modem view: the configured legs from the modem config file and the
/// usage legs from the data-cap tracker. The connectivity legs are not probed
/// on this front and are always `null`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ModemView {
    pub apn: Option<String>,
    /// The data cap in MB; `null` when none is configured.
    pub cap_mb: Option<i64>,
    pub connected: (),
    pub data_used_mb: Option<i64>,
    pub enabled: bool,
    pub iface: (),
    pub ip: (),
    pub operator: (),
    /// Cap used, in percent (two decimals).
    pub percent: Option<f64>,
    pub signal_quality: (),
    pub state: (),
    pub technology: (),
}

/// Compose the modem body from the modem config object and the store's usage
/// block. Pure, so the configured-vs-measured split is asserted against this
/// function rather than against a copy of it written inside a test.
pub(super) fn modem_body(
    cfg: &Map<String, Value>,
    usage: Option<&Map<String, Value>>,
) -> ModemView {
    let usage_num = |key: &str| usage.and_then(|u| u.get(key)).and_then(json_to_f64);
    ModemView {
        apn: cfg.get("apn").and_then(Value::as_str).map(str::to_owned),
        // cap_mb from the config cap_gb (GiB × 1024, truncated), overlaid by
        // the tracker's own cap. A configured cap is a config value, so an
        // absent one is `null` — no cap configured is not a cap of 0 MB,
        // which reads as "no data allowed".
        cap_mb: usage_num("cap_mb").map(|v| v as i64).or_else(|| {
            cfg.get("cap_gb")
                .and_then(json_to_f64)
                .map(|gb| (gb * 1024.0) as i64)
        }),
        // Unprobed on this front: no modem-status seam exists here.
        connected: (),
        // The daemon's data-cap tracker ships the cumulative usage as a
        // net.modem_usage event; a hit is the only source of a real figure.
        data_used_mb: usage_num("data_used_mb").map(|v| v as i64),
        enabled: cfg.get("enabled").is_some_and(json_truthy),
        iface: (),
        ip: (),
        operator: (),
        percent: usage_num("percent").map(round2),
        signal_quality: (),
        state: (),
        technology: (),
    }
}
