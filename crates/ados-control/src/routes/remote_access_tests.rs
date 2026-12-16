use std::sync::Arc;

use ados_control_core::auth::PairingState;
use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
use ados_control_core::state::PairingPaths;
use ados_tailscale::{ServeMode, ServeState, TailscaleState};

use super::*;

fn state_in(d: &std::path::Path) -> AppState {
    AppState::new(
        Arc::new(PairingState::with_path(d.join("pairing.json"))),
        StateIpcClient::disconnected(),
        MavlinkIpcClient::new(d.join("absent.sock")),
        LogdQueryClient::new(d.join("absent-logd.sock")),
        d.join("board.json"),
        PairingPaths {
            config: d.join("config.yaml"),
            pairing_json: d.join("pairing.json"),
            wfb_key_dir: d.join("wfb"),
            bind_state: d.join("bind-state.json"),
            profile_conf: d.join("profile.conf"),
            mesh_role: d.join("mesh-role"),
            relay_secret: d.join("relay-peer-secret"),
        },
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            d.join("dashboard-pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            d.join("mcp-token.json"),
        )),
    )
    .with_run_dir(d.to_path_buf())
}

fn published() -> TailscaleStatus {
    TailscaleStatus {
        schema: ados_tailscale::STATUS_SCHEMA,
        installed: true,
        version: Some("1.106.6".into()),
        backend_state: Some("Running".into()),
        dns_name: Some("drone-1.example-tailnet.ts.net".into()),
        tailnet: Some("example-tailnet.ts.net".into()),
        ips: vec!["100.64.0.1".parse().unwrap()],
        https_available: true,
        serve: ServeState {
            enabled: true,
            url: Some("https://drone-1.example-tailnet.ts.net".into()),
            mode: Some(ServeMode::ProxyProtocol),
        },
        ..TailscaleStatus::default()
    }
}

async fn body_json(response: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn refused_actions_answer_with_the_contract_error_bodies() {
    let cases = [
        (TailscaleError::NotInstalled, 409, "not_installed"),
        (TailscaleError::AlreadyInstalled, 409, "already_installed"),
        (TailscaleError::NotConnected, 409, "not_connected"),
        (
            TailscaleError::HttpsNotEnabled,
            412,
            "https_not_enabled_in_tailnet",
        ),
        (
            TailscaleError::Command("boom".into()),
            502,
            "tailscale_failed",
        ),
    ];
    for (error, status, code) in cases {
        let response = error_response(error);
        assert_eq!(response.status().as_u16(), status, "{code}");
        let body = body_json(response).await;
        assert_eq!(body["error"], code);
        if code == "https_not_enabled_in_tailnet" {
            assert_eq!(body["admin_url"], "https://login.tailscale.com/admin/dns");
        }
    }
}

#[tokio::test]
async fn a_fresh_sidecar_is_served_without_running_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let want = published();
    ados_tailscale::sidecar::write(&sidecar_path(&state), &want).unwrap();
    let Json(got) = get_tailscale(State(state)).await;
    assert_eq!(got.dns_name, want.dns_name);
    assert_eq!(got.serve, want.serve);
}

#[test]
fn the_status_block_reads_the_sidecar_and_the_tunnel_config() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let absent = remote_access_status(&state);
    assert_eq!(absent.tailscale.state, TailscaleState::Absent);
    assert_eq!(absent.tailscale.url, None);
    assert!(!absent.cloudflare.enabled);

    ados_tailscale::sidecar::write(&sidecar_path(&state), &published()).unwrap();
    std::fs::write(
        dir.path().join("config.yaml"),
        "remote_access:\n  provider: cloudflare\n  cloudflare:\n    enabled: true\n",
    )
    .unwrap();
    ados_control_core::config::forget_config_snapshot(&dir.path().join("config.yaml"));
    let on = remote_access_status(&state);
    assert_eq!(on.tailscale.state, TailscaleState::Running);
    assert_eq!(
        on.tailscale.url.as_deref(),
        Some("https://drone-1.example-tailnet.ts.net")
    );
    assert!(on.cloudflare.enabled);
    let wire = serde_json::to_value(&on).unwrap();
    assert_eq!(wire["tailscale"]["state"], "running");
}

#[test]
fn only_a_new_non_empty_address_set_restarts_video() {
    let a: Vec<IpAddr> = vec!["100.64.0.1".parse().unwrap()];
    let b: Vec<IpAddr> = vec!["100.100.100.100".parse().unwrap()];
    assert!(
        !tailnet_changed(None, &a),
        "the first reading is the baseline"
    );
    assert!(!tailnet_changed(Some(&a), &a));
    assert!(tailnet_changed(Some(&[]), &a), "a fresh login");
    assert!(tailnet_changed(Some(&a), &b), "a new address");
    assert!(!tailnet_changed(Some(&a), &[]), "a logout");
}

#[test]
fn the_publish_target_is_the_proxy_protocol_listener() {
    assert_eq!(
        ados_control_core::serve::PROXY_PROTOCOL_ADDR.port(),
        ados_tailscale::PROXY_PROTOCOL_PORT
    );
}
