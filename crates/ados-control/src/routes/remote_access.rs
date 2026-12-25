//! Remote access over Tailscale: the node's Tailscale state and the actions
//! that install it, log the node in, publish the control front over HTTPS on
//! the tailnet and log it out.
//!
//! - `GET  /api/remote-access/tailscale` → [`TailscaleStatus`], from the
//!   `tailscale-status` sidecar, read afresh when the sidecar is missing or
//!   older than [`STALE_AFTER`].
//! - `POST /api/remote-access/tailscale/install` → `202` status; `409
//!   already_installed`.
//! - `POST /api/remote-access/tailscale/connect {auth_key?}` → `{status,
//!   auth_url}`; `409 not_installed`.
//! - `POST /api/remote-access/tailscale/https {enabled}` → status; `412
//!   https_not_enabled_in_tailnet` with the admin link.
//! - `POST /api/remote-access/tailscale/logout` → status.
//!
//! The mutations take the edge's normal posture (the paired key or a dashboard
//! session) and are refused over the radio relay. Each rewrites the sidecar so
//! every surface sees the change at once. An auth key is passed straight to
//! the CLI layer and never logged.

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use ados_control_core::config::PairingConfig;
use ados_control_core::state::AppState;
use ados_tailscale::{TailscaleError, TailscaleStatus, TailscaleSummary};

/// A sidecar older than this is refreshed from the CLI on a read.
pub const STALE_AFTER: Duration = Duration::from_secs(15);

/// The sidecar under this node's run directory.
fn sidecar_path(state: &AppState) -> PathBuf {
    state
        .paths
        .run_dir
        .join(ados_protocol::paths::TAILSCALE_STATUS_JSON)
}

/// This process's install job over whatever the status carries: the install
/// runs here, so its progress is only current in memory.
fn with_install_job(mut status: TailscaleStatus) -> TailscaleStatus {
    if let Some(job) = ados_tailscale::install_job() {
        status.install_job = Some(job);
    }
    status
}

/// Record `status` in the sidecar and return it.
fn publish(state: &AppState, status: TailscaleStatus) -> TailscaleStatus {
    if let Err(e) = ados_tailscale::sidecar::write(&sidecar_path(state), &status) {
        tracing::warn!(error = %e, "tailscale_sidecar_write_failed");
    }
    status
}

/// Read the CLI now and record it.
async fn refresh(state: &AppState) -> TailscaleStatus {
    let status = ados_tailscale::status().await;
    publish(state, status)
}

/// The error body for a refused action.
fn error_response(e: TailscaleError) -> Response {
    let (status, body) = match &e {
        TailscaleError::NotInstalled => (StatusCode::CONFLICT, json!({"error": "not_installed"})),
        TailscaleError::AlreadyInstalled => {
            (StatusCode::CONFLICT, json!({"error": "already_installed"}))
        }
        TailscaleError::InstallRunning => {
            (StatusCode::CONFLICT, json!({"error": "install_running"}))
        }
        TailscaleError::NotConnected => (StatusCode::CONFLICT, json!({"error": "not_connected"})),
        TailscaleError::HttpsNotEnabled => (
            StatusCode::PRECONDITION_FAILED,
            json!({
                "error": "https_not_enabled_in_tailnet",
                "admin_url": ados_tailscale::HTTPS_ADMIN_URL,
            }),
        ),
        TailscaleError::Command(message) => (
            StatusCode::BAD_GATEWAY,
            json!({"error": "tailscale_failed", "message": message}),
        ),
    };
    (status, Json(body)).into_response()
}

/// `GET /api/remote-access/tailscale` → the node's Tailscale state.
pub async fn get_tailscale(State(state): State<AppState>) -> Json<TailscaleStatus> {
    let status = match ados_tailscale::sidecar::read(&sidecar_path(&state)) {
        Some((status, age)) if age < STALE_AFTER => status,
        _ => refresh(&state).await,
    };
    Json(with_install_job(status))
}

/// `POST /api/remote-access/tailscale/install` → `202` and the state with the
/// install job running.
#[allow(clippy::result_large_err)]
pub async fn post_install(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<TailscaleStatus>), Response> {
    ados_tailscale::install().await.map_err(error_response)?;
    tracing::info!("tailscale_install_started");
    Ok((StatusCode::ACCEPTED, Json(refresh(&state).await)))
}

/// The connect body: an optional auth key for an unattended login.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct TailscaleConnectRequest {
    #[serde(default)]
    pub auth_key: Option<String>,
}

/// The connect answer: the state, and the login link while a login is pending.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TailscaleConnectResult {
    pub status: TailscaleStatus,
    pub auth_url: Option<String>,
}

/// `POST /api/remote-access/tailscale/connect` → the login link, or the
/// connected state.
#[allow(clippy::result_large_err)]
pub async fn post_connect(
    State(state): State<AppState>,
    body: Option<Json<TailscaleConnectRequest>>,
) -> Result<Json<TailscaleConnectResult>, Response> {
    let request = body.map(|Json(b)| b).unwrap_or_default();
    let cfg = PairingConfig::cached(&state.pairing_paths.config);
    let hostname = ados_tailscale::hostname_for(&cfg.agent.name, &cfg.agent.device_id);
    let with_key = request
        .auth_key
        .as_deref()
        .is_some_and(|k| !k.trim().is_empty());
    let auth_url = ados_tailscale::connect(request.auth_key.as_deref(), &hostname)
        .await
        .map_err(error_response)?;
    tracing::info!(
        hostname = %hostname,
        with_key,
        login_pending = auth_url.is_some(),
        "tailscale_connect"
    );
    let status = with_install_job(refresh(&state).await);
    Ok(Json(TailscaleConnectResult { status, auth_url }))
}

/// The HTTPS publish body.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct TailscaleHttpsRequest {
    pub enabled: bool,
}

/// `POST /api/remote-access/tailscale/https` → the state with the publish on
/// or off.
#[allow(clippy::result_large_err)]
pub async fn post_https(
    State(state): State<AppState>,
    Json(request): Json<TailscaleHttpsRequest>,
) -> Result<Json<TailscaleStatus>, Response> {
    let status = ados_tailscale::set_https(request.enabled)
        .await
        .map_err(error_response)?;
    tracing::info!(
        enabled = request.enabled,
        mode = ?status.serve.mode,
        "tailscale_https_set"
    );
    Ok(Json(with_install_job(publish(&state, status))))
}

/// `POST /api/remote-access/tailscale/logout` → the logged-out state.
#[allow(clippy::result_large_err)]
pub async fn post_logout(State(state): State<AppState>) -> Result<Json<TailscaleStatus>, Response> {
    let status = ados_tailscale::logout().await.map_err(error_response)?;
    tracing::info!("tailscale_logout");
    Ok(Json(with_install_job(publish(&state, status))))
}

/// The `remote_access` block of `GET /api/status`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct RemoteAccessSummary {
    pub tailscale: TailscaleSummary,
    pub cloudflare: CloudflareSummary,
}

/// Whether the Cloudflare tunnel is configured on.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct CloudflareSummary {
    pub enabled: bool,
}

/// The `remote_access` block from the sidecar and the config, without running
/// the CLI: the status route is polled, and the supervisor keeps the sidecar
/// current. No sidecar reads as Tailscale absent.
pub fn remote_access_status(state: &AppState) -> RemoteAccessSummary {
    let tailscale = ados_tailscale::sidecar::read(&sidecar_path(state))
        .map(|(status, _)| status)
        .unwrap_or_default()
        .summary();
    RemoteAccessSummary {
        tailscale,
        cloudflare: CloudflareSummary {
            enabled: ados_control_core::config::cloudflare_tunnel_enabled(
                &state.pairing_paths.config,
            ),
        },
    }
}

/// How often the tailnet addresses are compared for the video restart.
const VIDEO_WATCH_INTERVAL: Duration = Duration::from_secs(10);

/// The video service unit restarted when the tailnet addresses change.
const VIDEO_UNIT: &str = "ados-video";

/// Restart the video service when this node's tailnet addresses change to a
/// new non-empty set (a fresh login, or a new address), so the media server
/// gathers WebRTC candidates on the tailnet interface. Only a running video
/// service is restarted; a node without one is left alone. The first reading
/// is the baseline.
pub async fn watch_tailnet_for_video() {
    let path = ados_tailscale::sidecar::default_path();
    let mut last: Option<Vec<IpAddr>> = None;
    let mut tick = tokio::time::interval(VIDEO_WATCH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let mut now = ados_protocol::tailnet::read_own_tailnet(&path).addrs;
        now.sort();
        if tailnet_changed(last.as_deref(), &now) && video_running().await {
            let outcome = ados_control_core::service_control::restart_unit(VIDEO_UNIT).await;
            tracing::info!(
                result = %outcome.get("status").and_then(|s| s.as_str()).unwrap_or("error"),
                "tailscale_video_restarted"
            );
        }
        last = Some(now);
    }
}

/// Whether the addresses moved from the previous reading to a different,
/// non-empty set. The first reading (`previous` is `None`) is no change.
fn tailnet_changed(previous: Option<&[IpAddr]>, now: &[IpAddr]) -> bool {
    matches!(previous, Some(prev) if prev != now) && !now.is_empty()
}

async fn video_running() -> bool {
    ados_proc::run::run(
        "systemctl",
        &["is-active", "--quiet", VIDEO_UNIT],
        &[],
        Duration::from_secs(5),
    )
    .await
    .success()
}

#[cfg(test)]
#[path = "remote_access_tests.rs"]
mod tests;
