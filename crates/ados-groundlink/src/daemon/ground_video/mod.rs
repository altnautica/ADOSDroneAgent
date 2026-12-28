//! `ados-groundlink --ground-video`: the ground station's media server.
//!
//! Runs mediamtx with the ground profile config, restarts it 3 s after any
//! exit with no attempt cap, and restarts it when it stops answering its control
//! API or stops taking in the video the radio delivers ([`watchdog`]). The [`fleet`] bridge makes every drone's paths:
//! `dNN-rtl`, onto which the slot's [`ingest`] publishes the decoded radio video
//! over loopback RTSP, `dNN-grid` and `dNN-main`, which the server pulls from a
//! drone on the hotspot, and `main`, the picture of the drone this station
//! shows. Browsers reach all of them through the agent's `/whep` route
//! (`127.0.0.1:8889/<path>/whep`).

pub mod config;
pub mod fleet;
pub mod ingest;
mod rtsp;
pub mod watchdog;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ados_link_model::selection::SELECTION_FILE;
use ados_protocol::mediamtx_api::{ApiKey, API_KEY_FILE};
use ados_protocol::shutdown::Shutdown;
use ados_video::mediamtx::{MediamtxManager, MediamtxProfile};

use fleet::FleetVideo;
use ingest::DeliveredPackets;
use watchdog::{StallWatchdog, Verdict, POLL_INTERVAL};

/// Delay before mediamtx is started again after it exits or is restarted.
pub const RESTART_DELAY: Duration = Duration::from_secs(3);

/// Run the ground media server until `shutdown` fires. `run_dir` is the agent's
/// runtime directory: the config is written under it and the control-API key is
/// published in it.
pub async fn run(shutdown: Shutdown, run_dir: PathBuf) {
    let config_dir = run_dir.join("mediamtx-gs");
    let mut manager = MediamtxManager::for_profile(MediamtxProfile::Ground, &config_dir);
    let key_file = run_dir.join(API_KEY_FILE);
    manager.set_api_key_path(key_file.clone());
    manager.set_pairing_json(ados_protocol::pairing_posture::pairing_json_path());

    // The bridge and its ingests outlive every mediamtx they publish to, and set
    // each one up anew.
    let delivered = DeliveredPackets::default();
    let fleet = FleetVideo {
        registry: PathBuf::from(crate::fleet::FLEET_REGISTRY_PATH),
        selection: PathBuf::from(SELECTION_FILE),
        run_dir: run_dir.clone(),
        api_key: key_file.clone(),
        api_port: manager.api_port(),
        drone_port: fleet::DRONE_HTTP_PORT,
        timing: fleet::Timing::default(),
    };
    let fleet_task = tokio::spawn(fleet.run(delivered.clone(), shutdown.clone()));

    while !shutdown.is_fired() {
        match write_config(&mut manager).await {
            Ok(()) => match manager.start().await {
                Ok(true) => {
                    tracing::info!("ground_mediamtx_started");
                    supervise(&mut manager, &key_file, &delivered, &shutdown).await;
                }
                Ok(false) => tracing::error!("ground_mediamtx_exited_on_start"),
                Err(e) => tracing::error!(error = %e, "ground_mediamtx_spawn_failed"),
            },
            Err(e) => tracing::error!(error = %e, "ground_mediamtx_config_write_failed"),
        }
        manager.stop().await;
        if shutdown.is_fired() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(RESTART_DELAY) => {}
            _ = shutdown.wait() => {}
        }
    }
    let _ = fleet_task.await;
    manager.stop().await;
}

/// Watch a running mediamtx until it exits, stops working or shutdown fires.
async fn supervise(
    manager: &mut MediamtxManager,
    key_file: &Path,
    delivered: &DeliveredPackets,
    shutdown: &Shutdown,
) {
    let mut wd = StallWatchdog::new();
    let mut tick = tokio::time::interval(POLL_INTERVAL);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = shutdown.wait() => return,
        }
        if !manager.is_running() {
            tracing::warn!("ground_mediamtx_exited");
            return;
        }
        manager.follow_pairing().await;
        let bytes = radio_bytes(manager.api_port(), key_file).await;
        match wd.observe(bytes, delivered.get(), Instant::now()) {
            Verdict::Healthy => {}
            Verdict::Silent => {
                tracing::warn!("ground_mediamtx_api_not_answering");
                return;
            }
            Verdict::Stalled => {
                tracing::warn!(bytes = ?bytes, "ground_mediamtx_inbound_stalled_while_delivering");
                return;
            }
        }
    }
}

/// What the media server took in on the radio's paths, `None` when it did not
/// answer.
async fn radio_bytes(api_port: u16, key_file: &Path) -> Option<u64> {
    let paths = fleet::list(api_port, &ApiKey::load(key_file)?).await?;
    let radio = paths.iter().filter(|p| fleet::is_radio_path(&p.name));
    Some(radio.map(|p| p.received).sum())
}

/// Render the ground config and write it for `manager`'s next start.
async fn write_config(manager: &mut MediamtxManager) -> std::io::Result<()> {
    manager
        .write_rendered(|credentials| {
            // A ground station on somebody's own computer with sharing off opens
            // no port on their network: the media server binds loopback too.
            let loopback_only = !ados_config::reachable_on_lan_now();
            let lan_ips = ados_video::mediamtx::detect_lan_ips();
            config::render(&lan_ips, loopback_only, credentials)
        })
        .await
}
