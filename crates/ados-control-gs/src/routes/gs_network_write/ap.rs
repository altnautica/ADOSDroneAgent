//! PUT /api/v1/ground-station/network/ap: save the access point's settings, then
//! have the network daemon apply them and start or stop it.

use ados_config::hotspot::HotspotRadio;

use super::*;
use crate::routes::gs_network::ap_view;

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
    /// Replaces the whole list; an empty one goes back to choosing the adapters
    /// automatically.
    #[serde(default)]
    pub radios: Option<Vec<HotspotRadio>>,
}

/// `PUT .../network/ap` → the AP leg of `GET .../network`, once applied.
///
/// Gates on the ground-station profile (404 on a drone) and refuses settings the
/// access point cannot run with 400 `E_AP_INVALID_CONFIG`. The name, the radios
/// and the on/off switch are saved to the agent config, and the `hotspot-enabled`
/// marker mirrored, before the daemon is asked for anything: it reads all three
/// from there. A save that fails is a 500 `E_AP_SAVE_FAILED` with nothing
/// changed.
///
/// The `ap_config` op then has the daemon apply them and wait for the radios. A
/// failed apply is a 500 `E_AP_APPLY_FAILED`, a hotspot of which no radio came up
/// a 500 `E_AP_START_FAILED`, an unreachable socket a 503; in each of those the
/// settings are saved and the daemon keeps trying. The passphrase alone reaches
/// only the daemon, so the 503 says it did not change.
///
/// Drones that joined hold the old name and passphrase, and nothing can hand
/// them new ones without a moment at which some have changed and others have
/// not. So a change of either is answered with a warning that they need a new
/// join file.
pub async fn put_network_ap(
    State(state): State<AppState>,
    Json(update): Json<ApUpdate>,
) -> Response {
    put_network_ap_at(
        &cmd_sock(),
        state.paths.config.clone(),
        &state.paths.run_dir,
        update,
        &ados_control_core::probe::offload(Joined::read)
            .await
            .unwrap_or_default(),
    )
    .await
}

/// The drones on the hotspot, and the passphrase they know.
#[derive(Debug, Default)]
pub(super) struct Joined {
    pub(super) drones: usize,
    pub(super) passphrase: String,
}

impl Joined {
    fn read() -> Self {
        let slots = crate::routes::gs_fleet_slot::registered_slots();
        Self {
            drones: slots
                .iter()
                .filter(|s| s.lan.is_some() && !s.via_router())
                .count(),
            passphrase: std::fs::read_to_string(ados_net::paths::AP_PASSPHRASE_PATH)
                .unwrap_or_default()
                .trim()
                .to_string(),
        }
    }

    /// What `update` costs them, on a hotspot that broadcast `ssid`.
    fn stranded_by(&self, update: &ApUpdate, ssid: Option<&str>) -> Option<String> {
        let renamed = update.ssid.is_some() && update.ssid.as_deref() != ssid;
        let rekeyed = update
            .passphrase
            .as_ref()
            .is_some_and(|p| *p != self.passphrase);
        (renamed || rekeyed)
            .then(|| stranded(self.drones, "hotspot"))
            .flatten()
    }
}

/// What a new name or passphrase of `network` costs the `drones` that joined it.
pub(super) fn stranded(drones: usize, network: &str) -> Option<String> {
    let drones = match drones {
        0 => return None,
        1 => "The drone that joined".to_string(),
        n => format!("The {n} drones that joined"),
    };
    Some(format!(
        "{drones} before this change cannot reach the {network} any more. Create a new join file and copy it to each of them."
    ))
}

pub(super) async fn put_network_ap_at(
    sock: &Path,
    config_path: PathBuf,
    run_dir: &Path,
    mut update: ApUpdate,
    joined: &Joined,
) -> Response {
    use ados_control_core::routes::error::coded;
    update.ssid = update.ssid.filter(|s| !s.is_empty());
    update.passphrase = update.passphrase.filter(|p| !p.is_empty());
    if let Err(msg) = validate_ap_update(&update) {
        return coded(StatusCode::BAD_REQUEST, "E_AP_INVALID_CONFIG", &msg);
    }

    let broadcast =
        ados_net::managers::read_hotspot_from(&run_dir.join(ados_protocol::paths::AP_GUARD_JSON))
            .map(|h| h.ssid);
    let stranded = joined.stranded_by(&update, broadcast.as_deref());
    // Beside what went wrong, once the change that strands them is saved.
    let and_stranded = |message: String| match &stranded {
        Some(why) => format!("{message} {why}"),
        None => message,
    };
    let renamed = update.ssid.is_some();
    let request = NetCommand::ApConfig {
        passphrase: update.passphrase.clone(),
    };
    // The passphrase is the daemon's own: nothing else keeps it.
    let new_passphrase = update.passphrase.is_some();
    let saves = update.ssid.is_some() || update.radios.is_some() || update.enabled.is_some();
    let to_save = config_path.clone();
    let saved = tokio::task::spawn_blocking(move || persist_hotspot(&to_save, &update))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = saved {
        tracing::error!(error = %e, "hotspot settings not saved");
        let msg = format!("The access point settings could not be saved: {e}");
        return coded(StatusCode::INTERNAL_SERVER_ERROR, "E_AP_SAVE_FAILED", &msg);
    }

    match net_cmd_at(sock, &request).await {
        NetCmd::Reply(_) => {}
        NetCmd::Error(msg) if msg.starts_with("E_AP_START_FAILED") => return coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_AP_START_FAILED",
            and_stranded("The settings are saved, but the access point did not start. The node keeps trying.".into()),
        ),
        NetCmd::Error(msg) => {
            return coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_AP_APPLY_FAILED",
                and_stranded(format!("The settings are saved, but could not be applied: {msg}")),
            )
        }
        NetCmd::Unavailable | NetCmd::TimedOut => {
            let msg = match (saves, new_passphrase) {
                (true, false) => "The settings are saved, but the node's network service did not answer. They apply when it starts.",
                (true, true) => "The settings are saved except the passphrase: the node's network service did not answer.",
                _ => "The passphrase is not changed: the node's network service did not answer.",
            };
            let msg = if renamed { and_stranded(msg.into()) } else { msg.into() };
            return coded(StatusCode::SERVICE_UNAVAILABLE, "E_AP_APPLY_FAILED", msg);
        }
    }
    let cfg = ados_config::schema::effective(&config_path).unwrap_or_default();
    let mut view = ap_view(&cfg, run_dir).await;
    view.warnings.extend(stranded);
    Json(view).into_response()
}

/// Check the settings before they are saved or reach the daemon, with the rules
/// the daemon applies before they reach a hostapd config. A name the access
/// point would not broadcast as written is refused too, rather than saved and
/// silently replaced.
pub(super) fn validate_ap_update(update: &ApUpdate) -> Result<(), String> {
    use ados_net::managers::{honoured_ssid, validate_ap_settings, AP_SSID_PREFIX};
    validate_ap_settings(
        update.ssid.as_deref(),
        update.passphrase.as_deref(),
        update.radios.as_deref(),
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
/// line. The unit commands a config write normally issues are left out: the
/// `ap_config` op that follows does the same, and answers for the result.
pub(super) fn persist_hotspot(config_path: &Path, update: &ApUpdate) -> Result<(), String> {
    use serde_norway::Value as Yaml;
    let key = |name: &str| Yaml::String(name.to_string());
    let write = update_config(config_path, |root| {
        let before = root.clone();
        let hotspot = section_path(root, &["network", "hotspot"]);
        if let Some(radios) = &update.radios {
            let rows = serde_norway::to_value(radios).map_err(|e| e.to_string())?;
            hotspot.insert(key("radios"), rows);
        }
        if let Some(s) = &update.ssid {
            hotspot.insert(key("ssid"), key(s));
        }
        if let Some(on) = update.enabled {
            hotspot.insert(key("enabled"), Yaml::Bool(on));
        }
        Ok((before, root.clone()))
    })
    .map_err(|e| e.to_string())?;
    let (before, after) = write.value;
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
        None => Ok(()),
    }
}
