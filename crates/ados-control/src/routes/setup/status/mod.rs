//! `GET /api/v1/setup/status`: everything a setup surface shows, in one
//! document. Polled, and served without a credential, so the slow probes behind
//! it are stored ones and the rest are bounded.

pub(crate) mod net;
mod steps;
mod urls;
mod video;

use std::collections::BTreeSet;
use std::path::Path;

use ados_control_core::probe::{offload, unit_is_active};
use ados_control_core::state::AppState;
use ados_net::managers::read_hotspot_from;
use ados_protocol::contracts::PROFILES;
use ados_protocol::pairing_posture::Pairing;
use ados_protocol::paths::{AP_GUARD_JSON, TAILSCALE_STATUS_JSON};
use ados_protocol::sidecar::read_fresh_from;
use ados_tailscale::{TailscaleStatus, STATUS_SCHEMA};
use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::Json;
use serde_json::Value;

use self::net::Names;
use super::detect::host::Host;
use super::detect::{self, Detection};
use super::hardware::{self, Fc, Subject};
use super::model::{
    GroundRole, MavlinkAccess, NetworkStatus, ProfileSource, ProfileSuggestion, RemoteAccessStatus,
    RemoteProvider, RemoteState, SetupState, SetupStatus, SetupStepState,
};
use super::{wizard, Config};
use crate::routes::{lcd, peripherals::modem};

/// The ground station's media server, up while it serves the video it receives.
const GROUND_MEDIA_UNIT: &str = "ados-mediamtx-gs";

/// A radio key file is exactly this long; a truncated one is no key.
const RADIO_KEY_BYTES: u64 = 64;

/// `GET /api/v1/setup/status`.
pub async fn get(State(state): State<AppState>, headers: HeaderMap) -> Json<SetupStatus> {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    Json(build(&state, host).await)
}

/// The stored profile detection, shaped for the wizard.
pub(crate) fn suggestion(config: &Config, found: Detection) -> ProfileSuggestion {
    ProfileSuggestion {
        detected: found.profile,
        source: found.source,
        ground_role_hint: GroundRole::parse(config.text("/ground_station/role"))
            .unwrap_or(GroundRole::Direct),
        ground_score: found.ground_score,
        air_score: found.air_score,
        visor_score: found.visor_score,
        signals: found.signals,
        confirmed: PROFILES.contains(&config.text("/agent/profile")),
        detected_at: found.detected_at,
    }
}

/// What the filesystem and the kernel say, read in one blocking pass.
#[derive(Default)]
struct Local {
    names: Names,
    host: Host,
    display_skipped: bool,
    radio_bound: bool,
    /// The station made its key and no drone has it yet.
    radio_ready: bool,
    /// The name the hotspot broadcasts, from the daemon that runs it.
    hotspot_ssid: Option<String>,
}

fn read_local(etc_dir: &Path, key_dir: &Path, run_dir: &Path) -> Local {
    let conf = lcd::display_conf(&etc_dir.join("display.conf")).unwrap_or_default();
    let keyed = std::fs::metadata(key_dir.join("rx.key")).is_ok_and(|m| m.len() == RADIO_KEY_BYTES);
    let radio_ready = ados_protocol::first_drone::awaits_drone_in(key_dir);
    Local {
        names: Names::read(),
        host: Host::default(),
        display_skipped: conf.get("display_id").is_some_and(|id| id == "none"),
        radio_bound: keyed && !radio_ready,
        radio_ready,
        hotspot_ssid: read_hotspot_from(&run_dir.join(AP_GUARD_JSON)).map(|h| h.ssid),
    }
}

async fn build(state: &AppState, host_header: Option<&str>) -> SetupStatus {
    let paths = &state.paths;
    let config_path = paths.config.clone();
    let config = offload(move || Config::read(&config_path))
        .await
        .unwrap_or(Config(Value::Null));
    let suggestion = suggestion(&config, detect::current(state).await);
    let profile = config.text("/agent/profile");
    let checked = match profile {
        "auto" => suggestion.detected.as_str(),
        explicit => explicit,
    };
    let ground = checked == "ground_station";
    let role = match config.text("/ground_station/role") {
        "" => "direct",
        role => role,
    };

    let (etc_dir, keys, run_dir) = (
        paths.etc_dir.clone(),
        state.pairing_paths.wfb_key_dir.clone(),
        paths.run_dir.clone(),
    );
    let (video, local, modem, hardware, remote, ground_video) = tokio::join!(
        video::access(state, &config, ground),
        offload(move || read_local(&etc_dir, &keys, &run_dir)),
        modem::detect(),
        hardware::recent(state, Subject::new(checked, role)),
        remote_access(&config),
        async { ground && unit_is_active(GROUND_MEDIA_UNIT).await },
    );
    let local = local.unwrap_or_default();
    let names = &local.names;
    let port = net::front_port();
    let dialled = names.dialled(host_header, port, &config);
    let base_url = format!("http://{dialled}");
    // The host an address for another machine is built on. This node's own
    // pages keep the host the caller dialled.
    let lan_host = match names.lan_host() {
        none if none.is_empty() => dialled.split(':').next().unwrap_or("").to_string(),
        host => host,
    };

    let identity = ados_control_core::config::PairingConfig::cached(&state.pairing_paths.config);
    let device_id = &identity.agent.device_id;
    let mut network = network_status(&config, &local, modem.as_ref(), port, device_id);
    if network.uplink_kind.as_deref() == Some("wifi") {
        network.wifi_ssid = net::wifi_ssid(&local.host.wlan_interfaces()).await;
        network.rssi_dbm = net::wifi_rssi_dbm(&local.host, None);
    }
    let fc = Fc::from_state(state);
    let mavlink = mavlink_access(&config, &fc, &lan_host);
    let mut video = video;
    video.public_whep_url = some_text(config.text("/remote_access/cloudflare/video_whep_url"));
    let mission_control = urls::mission_control(&config);
    let tailnet = tailnet_url(&paths.run_dir);
    let access_urls = urls::list(&urls::Reach {
        base_url: &base_url,
        port,
        names,
        video: &video,
        mavlink: &mavlink,
        remote: &remote,
        config: &config,
        mission_control: &mission_control,
        tailnet: tailnet.as_deref(),
    });

    let region = config
        .text("/network/regulatory/region")
        .trim()
        .to_uppercase();
    let pinned = config.text("/network/regulatory/mode") == "region" && !region.is_empty();
    let mut steps = steps::all(&steps::Inputs {
        profile,
        profile_confirmed: suggestion.confirmed,
        network_up: !names.ips.is_empty() || network.hotspot_enabled,
        fc_connected: fc.connected,
        video_running: video.state == "running",
        tunnel_running: remote.status == RemoteState::Running,
        region: pinned.then_some(region.as_str()),
        hardware: &hardware,
        display_skipped: local.display_skipped,
        radio_bound: ground && local.radio_bound,
        radio_ready: ground && local.radio_ready,
        ground_video,
        mission_control: &mission_control,
    });
    let var_dir = paths.var_dir.clone();
    let skipped = wizard::read(&var_dir).skipped_steps;
    steps::defer(&mut steps, &skipped);
    let complete: BTreeSet<String> = steps
        .iter()
        .filter(|s| s.state == SetupStepState::Complete)
        .map(|s| s.id.clone())
        .collect();
    let wizard = offload(move || wizard::record_complete(&var_dir, &complete))
        .await
        .unwrap_or_default();
    let next = steps
        .iter()
        .find(|s| s.state == SetupStepState::NeedsAction);

    SetupStatus {
        version: state.agent_version(),
        device_id: device_id.clone(),
        device_name: config.text("/agent/name").to_string(),
        profile: profile.to_string(),
        ground_role: role.to_string(),
        setup_complete: wizard.setup_finalized || next.is_none(),
        setup_finalized: wizard.setup_finalized,
        setup_skipped: wizard.setup_skipped,
        // A running node always has a profile, chosen or detected.
        setup_state: SetupState::Configured,
        profile_source: if suggestion.confirmed {
            ProfileSource::User
        } else {
            suggestion.source.into()
        },
        completion_percent: steps::percent(&steps, &wizard.ever_completed_steps),
        next_action: next.map_or_else(
            || "Open Mission Control or continue optional remote access setup".to_string(),
            |s| s.detail.clone(),
        ),
        steps,
        access_urls,
        network,
        mavlink,
        video,
        remote_access: remote,
        profile_suggestion: suggestion,
        hardware_check: Some(hardware),
        skipped_steps: wizard.skipped_steps.into_iter().collect(),
        paired: matches!(state.pairing.current(), Pairing::Paired(_)),
        lan_host,
    }
}

fn some_text(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

fn network_status(
    config: &Config,
    local: &Local,
    modem: Option<&modem::Modem>,
    port: u16,
    device_id: &str,
) -> NetworkStatus {
    let uplink = net::uplink_kind(&local.host.uplinks(), modem);
    NetworkStatus {
        hostname: local.names.hostname.clone(),
        mdns_host: local.names.mdns.clone(),
        api_port: port,
        hotspot_enabled: config.on("/network/hotspot/enabled"),
        // With nothing running yet, the name it would come up under.
        hotspot_ssid: local.hotspot_ssid.clone().unwrap_or_else(|| {
            ados_net::managers::resolve_ssid(config.text("/network/hotspot/ssid"), device_id)
        }),
        local_ips: local.names.ips.clone(),
        uplink_kind: uplink.map(str::to_string),
        ip_addresses: local.names.by_interface.clone(),
        ..NetworkStatus::default()
    }
}

fn mavlink_access(config: &Config, fc: &Fc, lan_host: &str) -> MavlinkAccess {
    MavlinkAccess {
        connected: fc.connected,
        port: Some(fc.port.clone().unwrap_or_default()),
        baud: fc.baud,
        websocket_url: Some(format!("ws://{lan_host}:{}/", net::mavlink_ws_port(config))),
        public_websocket_url: some_text(config.text("/remote_access/cloudflare/mavlink_ws_url")),
        tcp_url: net::mavlink_tcp_port(config).map(|port| format!("tcp://{lan_host}:{port}")),
        authenticated_websocket_path: None,
        authenticated_websocket_url: None,
    }
}

async fn remote_access(config: &Config) -> RemoteAccessStatus {
    let tunnel = |key: &str| config.text(&format!("/remote_access/cloudflare/{key}"));
    let enabled = config.on("/remote_access/cloudflare/enabled");
    let configured = enabled && Path::new(tunnel("token_path")).is_file();
    let (status, error) = if !enabled {
        (RemoteState::Disabled, "")
    } else if !configured {
        let error = "Cloudflare tunnel is enabled but no token is installed";
        (RemoteState::Error, error)
    } else if unit_is_active(tunnel("service_name")).await {
        (RemoteState::Running, "")
    } else {
        (RemoteState::Stopped, "")
    };
    let mut public_urls: Vec<String> = config
        .list("/remote_access/public_urls")
        .iter()
        .filter_map(|u| u.as_str().map(str::to_string))
        .collect();
    for key in ["setup_url", "api_url", "video_whep_url", "mavlink_ws_url"] {
        let url = tunnel(key);
        if !url.is_empty() && !public_urls.iter().any(|u| u == url) {
            public_urls.push(url.to_string());
        }
    }
    RemoteAccessStatus {
        provider: match config.text("/remote_access/provider") {
            "cloudflare" => RemoteProvider::Cloudflare,
            "tailscale" => RemoteProvider::Tailscale,
            _ => RemoteProvider::None,
        },
        enabled,
        configured,
        status,
        public_urls,
        error: error.to_string(),
    }
}

/// The node's HTTPS address on its tailnet, while it is published there.
fn tailnet_url(run_dir: &Path) -> Option<String> {
    let path = run_dir.join(TAILSCALE_STATUS_JSON);
    let now = std::time::SystemTime::now();
    let status: TailscaleStatus = read_fresh_from(&path, "tailscale-status", now).fresh()?;
    (status.schema == STATUS_SCHEMA && status.serve.enabled)
        .then_some(status.serve.url)
        .flatten()
        .filter(|url| url.starts_with("https://"))
}

#[cfg(test)]
mod tests;
