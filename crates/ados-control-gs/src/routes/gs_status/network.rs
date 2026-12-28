//! The `network` sub-block (AP-only view).

use super::*;

/// The AP-only network view the `/status` route carries.
///
/// The hotspot's state is the one its owner, the network daemon, publishes: the
/// name it broadcasts, and whether a radio says it is on the air. `ap_ip` is the
/// station's address on it, `null` while no radio is. Without that daemon
/// `ap_ssid` still resolves off config, by the rule the daemon applies. `usb_ip`
/// stays the static null leg. `uplink_type` / `uplink_reachable` come from the
/// uplink router's active-uplink sentinel (see [`uplink_view`]).
///
/// This is the I/O shell: the composition stays pure in
/// [`network_view_compose`].
pub(super) async fn network_view(state: &AppState) -> NetworkView {
    let cfg = ados_control_core::config::load_config_object(&state.pairing_paths.config);
    let hotspot = ados_net::managers::read_hotspot_from(
        &state
            .paths
            .run_dir
            .join(ados_protocol::paths::AP_GUARD_JSON),
    );
    let running = hotspot
        .as_ref()
        .is_some_and(|h| h.radios.iter().any(|r| r.up));
    let router_running = ados_control_core::probe::unit_is_active(UPLINK_ROUTER_UNIT).await;
    let uplink = uplink_view(
        &uplink_active_flag_path(&state.paths.run_dir),
        router_running,
    );
    let identity = ados_control_core::config::device_id_file_for(&state.pairing_paths.config);
    let ssid = match hotspot {
        Some(live) => live.ssid,
        None => ap_ssid_from_config(&cfg, &identity),
    };
    network_view_compose(&ssid, running, uplink)
}

/// `(uplink_type, uplink_reachable)` from the uplink router's sentinel.
///
/// A present sentinel names the selected uplink, mapped to its kind (`eth`,
/// `wifi`, `cellular`, `usb`, else the interface name), with the router's last
/// reachability verdict. An absent sentinel while the router runs is the
/// router's own "no uplink" (`"none"`, unreachable). Anything else (the router
/// not running, an unreadable or malformed file) is unknown: both null, which a
/// reader renders as "—" rather than as offline.
pub(super) fn uplink_view(flag: &Path, router_running: bool) -> (Option<String>, Option<bool>) {
    #[derive(Deserialize)]
    struct Flag {
        active_uplink: String,
        internet_reachable: bool,
    }
    match std::fs::read_to_string(flag) {
        Ok(text) => match serde_json::from_str::<Flag>(&text) {
            Ok(f) => {
                let name = f.active_uplink.trim();
                let kind = if name.starts_with("eth") {
                    "eth"
                } else if name.starts_with("wlan") {
                    "wifi"
                } else if name.starts_with("wwan") {
                    "cellular"
                } else if name.starts_with("usb") {
                    "usb"
                } else {
                    name
                };
                (Some(kind.to_owned()), Some(f.internet_reachable))
            }
            Err(_) => (None, None),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && router_running => {
            (Some("none".to_owned()), Some(false))
        }
        Err(_) => (None, None),
    }
}

/// The `/status` network block: the AP view and the uplink verdict.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct NetworkView {
    /// The station's address on its hotspot while a radio is on the air, else
    /// `null`.
    pub ap_ip: Option<&'static str>,
    /// The resolved AP SSID, reported whether or not the AP runs.
    pub ap_ssid: String,
    /// The router's last reachability verdict; `null` when unknown.
    pub uplink_reachable: Option<bool>,
    /// `eth`, `wifi`, `cellular`, `usb`, `none` or the interface name; `null`
    /// when unknown.
    pub uplink_type: Option<String>,
    /// No USB gadget network is reported; always `null`.
    pub usb_ip: (),
}

/// Compose the `_network_view` body from the resolved SSID, the live running
/// flag and the uplink verdict. Split out so the shape + the running-vs-not-running
/// gating are unit tested without the IO. `ap_ip` is the gateway while
/// running, else null; `ap_ssid` is the resolved SSID either way.
pub(super) fn network_view_compose(
    ap_ssid: &str,
    running: bool,
    uplink: (Option<String>, Option<bool>),
) -> NetworkView {
    let (uplink_type, uplink_reachable) = uplink;
    NetworkView {
        ap_ip: running.then_some(ados_net::managers::AP_ADDR),
        ap_ssid: ap_ssid.to_owned(),
        uplink_reachable,
        uplink_type,
        usb_ip: (),
    }
}

/// The resolved AP SSID from config, by the rule the AP owner broadcasts under
/// ([`ados_net::managers::resolve_ssid`]). The device id resolves against the
/// identity file `identity`.
pub(super) fn ap_ssid_from_config(cfg: &Value, identity: &std::path::Path) -> String {
    let configured = cfg
        .get("network")
        .filter(|v| v.is_object())
        .and_then(|v| v.get("hotspot"))
        .filter(|v| v.is_object())
        .and_then(|h| h.get("ssid"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let configured_id = cfg
        .get("agent")
        .filter(|v| v.is_object())
        .and_then(|v| v.get("device_id"))
        .and_then(Value::as_str);
    ados_net::managers::resolve_ssid(
        configured,
        &ados_protocol::identity::device_id_at(identity, configured_id),
    )
}
