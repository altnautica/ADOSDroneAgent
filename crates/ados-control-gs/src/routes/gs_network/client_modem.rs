//! The Wi-Fi client and cellular modem legs of the aggregate network view.

use ados_control_core::readings::round2;

use super::*;

/// The Wi-Fi client leg. Reads the live station status from the `ados-net`
/// command socket's `wifi_status` op and the `enabled_on_boot` flag from the
/// client config file, reshaping to the `_wifi_client_view` shape
/// `{enabled_on_boot, connected, ssid, signal, ip}`. An unreachable socket
/// degrades to the full default shape.
pub(super) async fn wifi_client_view() -> WifiClientLeg {
    let status = wifi_status(&wifi_cmd_sock()).await;
    let enabled_on_boot = ados_control_core::sidecar::read_object(
        &gs_wifi_client_json(),
        "ground-station-wifi-client",
        std::time::SystemTime::now(),
    )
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
///   `operator`, `state`, `data_used_mb`, `percent`) — from the net daemon's
///   `modem_status` op, and `null` when the daemon or the modem did not report
///   them, never a default that reads as a measurement.
///
/// Shared with the `PUT .../network/modem` write route, so the PUT response is
/// the GET response over the freshly-persisted config.
pub(crate) async fn modem_view() -> ModemView {
    let cfg = ados_control_core::sidecar::read_object(
        &gs_modem_json(),
        "ground-station-modem",
        std::time::SystemTime::now(),
    )
    .unwrap_or_default();
    modem_body(&cfg, &modem_report(&wifi_cmd_sock()).await)
}

/// What the net daemon reports about the modem. A `None` half was not reported.
#[derive(Debug, Default, Deserialize)]
pub(super) struct ModemReport {
    /// The live modem; `None` when it did not answer in time.
    pub modem: Option<LiveModem>,
    /// The data-cap tracker's cumulative usage.
    pub usage: Option<ModemUsage>,
}

/// The usage figures the view projects.
#[derive(Debug, Deserialize)]
pub(super) struct ModemUsage {
    pub data_used_mb: i64,
    /// The cap the tracker enforces, the default one when none is configured.
    pub cap_mb: i64,
}

/// Ask the net daemon for the modem over its command socket. An unreachable
/// daemon, or one that refuses the op, reports nothing.
pub(super) async fn modem_report(sock: &Path) -> ModemReport {
    use ados_control_core::ipc::cmd;
    let Ok(reply) = cmd::roundtrip(sock, &NetCommand::ModemStatus {}, cmd::QUICK).await else {
        return ModemReport::default();
    };
    serde_json::from_value(reply).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "modem_status_reply_unreadable");
        ModemReport::default()
    })
}

/// The modem view: the configured legs from the modem config file, the live
/// legs from the net daemon. A live leg is `null` when it was not reported.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ModemView {
    pub apn: Option<String>,
    /// The data cap in MB: the configured one, else the default the daemon
    /// enforces; `null` when neither is known.
    pub cap_mb: Option<i64>,
    /// Whether a data session is up.
    pub connected: Option<bool>,
    pub data_used_mb: Option<i64>,
    pub enabled: bool,
    pub iface: Option<String>,
    pub ip: Option<String>,
    pub operator: Option<String>,
    /// Cap used, in percent (two decimals); `null` with no cap.
    pub percent: Option<f64>,
    /// Signal quality in percent.
    pub signal_quality: Option<u8>,
    /// The modem's state name (`registered`, `connected`, ...).
    pub state: Option<String>,
    /// The access technology (`lte`, `5g`, `hspa`, ...).
    pub technology: Option<String>,
}

/// Compose the modem body from the modem config object and the daemon's
/// report. Pure, so the configured-vs-measured split is asserted against this
/// function rather than against a copy of it written inside a test.
pub(super) fn modem_body(cfg: &Map<String, Value>, report: &ModemReport) -> ModemView {
    let live = report.modem.as_ref();
    let text = |leg: fn(&LiveModem) -> &Option<String>| live.and_then(|m| leg(m).clone());
    // The configured cap (GiB × 1024, truncated) wins: the tracker picks up a
    // changed cap on its next poll, up to a minute after the write this view
    // answers.
    let cap_mb = cfg
        .get("cap_gb")
        .and_then(json_to_f64)
        .map(|gb| (gb * 1024.0) as i64)
        .or_else(|| report.usage.as_ref().map(|u| u.cap_mb));
    let data_used_mb = report.usage.as_ref().map(|u| u.data_used_mb);
    ModemView {
        apn: cfg.get("apn").and_then(Value::as_str).map(str::to_owned),
        cap_mb,
        connected: live.and_then(|m| m.connected),
        data_used_mb,
        enabled: cfg.get("enabled").is_some_and(json_truthy),
        iface: text(|m| &m.iface),
        ip: text(|m| &m.ip),
        operator: text(|m| &m.operator),
        percent: data_used_mb
            .zip(cap_mb.filter(|cap| *cap > 0))
            .map(|(used, cap)| round2(used as f64 / cap as f64 * 100.0)),
        signal_quality: live.and_then(|m| m.signal_quality),
        state: text(|m| &m.state),
        technology: text(|m| &m.technology),
    }
}
