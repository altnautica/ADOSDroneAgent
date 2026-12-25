//! PUT /api/v1/ground-station/network/ap: save the access point's settings, then
//! have the network daemon apply them and start or stop it.

use super::*;

/// The `PUT .../network/ap` request body.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ApUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Starts with `ADOS-GS-`; an empty string means "unchanged".
    #[serde(default)]
    pub ssid: Option<String>,
    /// Write-only: no read returns it. An empty string means "unchanged".
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub channel: Option<i64>,
}

/// `PUT .../network/ap` → the `_ap_view` body.
///
/// Gates on the ground-station profile (404 on a drone) and refuses settings the
/// access point cannot run with 400 `E_AP_INVALID_CONFIG`. The name, channel and
/// on/off switch are saved to the agent config, and the `hotspot-enabled` marker
/// mirrored, before the daemon is asked for anything: both access-point units
/// refuse to start without the marker, and the daemon reads the saved name and
/// channel when it starts. A save that fails is a 500 `E_AP_SAVE_FAILED` with
/// nothing changed.
///
/// The `ap_config` op then applies the change through the daemon's live hostapd
/// manager. A failed apply is a 500 `E_AP_APPLY_FAILED`, an access point that did
/// not come up a 500 `E_AP_START_FAILED`, an unreachable socket a 503; in each of
/// those the settings are saved and the daemon keeps trying. The passphrase alone
/// reaches only the daemon, so the 503 says it did not change.
pub async fn put_network_ap(
    State(state): State<AppState>,
    Json(update): Json<ApUpdate>,
) -> Response {
    put_network_ap_at(&cmd_sock(), state.paths.config.clone(), update).await
}

pub(super) async fn put_network_ap_at(
    sock: &Path,
    config_path: PathBuf,
    mut update: ApUpdate,
) -> Response {
    use ados_control_core::routes::error::coded;
    update.ssid = update.ssid.filter(|s| !s.is_empty());
    update.passphrase = update.passphrase.filter(|p| !p.is_empty());
    if let Err(msg) = validate_ap_update(&update) {
        return coded(StatusCode::BAD_REQUEST, "E_AP_INVALID_CONFIG", &msg);
    }

    let request = NetCommand::ApConfig {
        ssid: update.ssid.clone(),
        passphrase: update.passphrase.clone(),
        channel: update.channel.and_then(|c| u32::try_from(c).ok()),
        enabled: update.enabled,
    };
    // The passphrase is the daemon's own: nothing else keeps it.
    let new_passphrase = update.passphrase.is_some();
    let saves = update.ssid.is_some() || update.channel.is_some() || update.enabled.is_some();
    let saved = tokio::task::spawn_blocking(move || persist_hotspot(&config_path, &update))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    let enabled = match saved {
        Ok(enabled) => enabled,
        Err(e) => {
            tracing::error!(error = %e, "hotspot settings not saved");
            let msg = format!("The access point settings could not be saved: {e}");
            return coded(StatusCode::INTERNAL_SERVER_ERROR, "E_AP_SAVE_FAILED", &msg);
        }
    };

    let mut view = match net_cmd_at(sock, &request).await {
        NetCmd::Reply(view) => view,
        NetCmd::Error(msg) if msg.starts_with("E_AP_START_FAILED") => return coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_AP_START_FAILED",
            "The settings are saved, but the access point did not start. The node keeps trying.",
        ),
        NetCmd::Error(msg) => {
            return coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_AP_APPLY_FAILED",
                format!("The settings are saved, but could not be applied: {msg}"),
            )
        }
        NetCmd::Unavailable | NetCmd::TimedOut => {
            let msg = match (saves, new_passphrase) {
                (true, false) => "The settings are saved, but the node's network service did not answer. They apply when it starts.",
                (true, true) => "The settings are saved except the passphrase: the node's network service did not answer.",
                _ => "The passphrase is not changed: the node's network service did not answer.",
            };
            return coded(StatusCode::SERVICE_UNAVAILABLE, "E_AP_APPLY_FAILED", msg);
        }
    };
    // The daemon knows the running state; the switch is the saved setting.
    view.insert("enabled".to_string(), json!(enabled));
    Json(Value::Object(view)).into_response()
}

/// Check the settings before they are saved or reach the daemon, with the rules
/// the daemon applies before they reach `hostapd.conf`: SSID 1-32 bytes with no
/// control characters, passphrase 8-63 printable ASCII, channel 1-13. A name the
/// access point would not broadcast as written is refused too, rather than
/// saved and silently replaced.
pub(super) fn validate_ap_update(update: &ApUpdate) -> Result<(), String> {
    use ados_net::managers::{honoured_ssid, validate_ap_settings, AP_SSID_PREFIX};
    let channel = update.channel.map(|c| u32::try_from(c).unwrap_or(0));
    validate_ap_settings(
        update.ssid.as_deref(),
        update.passphrase.as_deref(),
        channel,
    )?;
    match update.ssid.as_deref() {
        Some(ssid) if honoured_ssid(ssid).is_none() => {
            Err(format!("The network name must start with {AP_SSID_PREFIX}"))
        }
        _ => Ok(()),
    }
}

/// Merge the supplied settings into `network.hotspot` through the shared config
/// store, preserving every other key, and bring the `hotspot-enabled` marker in
/// line. Returns the switch as saved. The unit commands a config write normally
/// issues are left out: the daemon starts, stops and restarts the units itself,
/// and a second restart would race it.
pub(super) fn persist_hotspot(config_path: &Path, update: &ApUpdate) -> Result<bool, String> {
    use serde_norway::Value as Yaml;
    let key = |name: &str| Yaml::String(name.to_string());
    let write = update_config(config_path, |root| {
        let before = root.clone();
        let hotspot = section_path(root, &["network", "hotspot"]);
        if let Some(c) = update.channel {
            hotspot.insert(key("channel"), Yaml::Number(c.into()));
        }
        if let Some(s) = &update.ssid {
            hotspot.insert(key("ssid"), key(s));
        }
        if let Some(on) = update.enabled {
            hotspot.insert(key("enabled"), Yaml::Bool(on));
        }
        let enabled = hotspot.get("enabled").and_then(Yaml::as_bool);
        Ok((before, root.clone(), enabled.unwrap_or(false)))
    })
    .map_err(|e| e.to_string())?;
    let (before, after, enabled) = write.value;
    let as_json = |m| serde_json::to_value(Yaml::Mapping(m)).map_err(|e| e.to_string());
    let etc_dir = config_path.parent().unwrap_or(Path::new("."));
    let report =
        ados_config::side_effects::apply(&as_json(before)?, &as_json(after)?, etc_dir, &|_, _| {
            true
        });
    match report
        .failures
        .into_iter()
        .find(|f| f.starts_with("hotspot-enabled"))
    {
        Some(failure) => Err(failure),
        None => Ok(enabled),
    }
}
