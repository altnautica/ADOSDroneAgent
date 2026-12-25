//! `ados-groundlink --ground-video`: the ground station's media server.
//!
//! Runs mediamtx with the ground profile config, restarts it 3 s after any
//! exit with no attempt cap, and restarts it when its inbound counter stalls
//! while the radio is delivering. The [`ingest`] publishes the decoded radio
//! video, which arrives on UDP 5600, onto path `main` over loopback RTSP.
//! Browsers reach it through the agent's `/whep` route
//! (`127.0.0.1:8889/main/whep`).

pub mod config;
pub mod ingest;
mod rtsp;
pub mod watchdog;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ados_protocol::mediamtx_api::API_KEY_FILE;
use ados_protocol::shutdown::Shutdown;
use ados_video::mediamtx::{MediamtxManager, MediamtxProfile, DEFAULT_RTSP_PORT, MAIN_PATH};

use ingest::{DeliveredPackets, Ingest};
use watchdog::{StallWatchdog, Verdict, POLL_INTERVAL};

/// Delay before mediamtx is started again after it exits or is restarted.
pub const RESTART_DELAY: Duration = Duration::from_secs(3);

/// Run the ground media server until `shutdown` fires. `run_dir` is the agent's
/// runtime directory: the config is written under it and the control-API key is
/// published in it.
pub async fn run(shutdown: Shutdown, run_dir: PathBuf) {
    let config_dir = run_dir.join("mediamtx-gs");
    let mut manager = MediamtxManager::for_profile(MediamtxProfile::Ground, &config_dir);
    manager.set_api_key_path(run_dir.join(API_KEY_FILE));
    manager.set_pairing_json(ados_protocol::pairing_posture::pairing_json_path());

    // The ingest outlives every mediamtx it publishes to.
    let delivered = DeliveredPackets::default();
    let ingest = Ingest {
        listen: SocketAddr::from((Ipv4Addr::LOCALHOST, crate::fanout::INGEST_PORT)),
        rtsp: SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_RTSP_PORT)),
        path: MAIN_PATH,
        idle_after: ingest::IDLE_AFTER,
        retry_after: ingest::RETRY_AFTER,
    };
    let ingest_task = tokio::spawn(ingest.run(delivered.clone(), shutdown.clone()));

    while !shutdown.is_fired() {
        match write_config(&mut manager).await {
            Ok(()) => match manager.start().await {
                Ok(true) => {
                    tracing::info!("ground_mediamtx_started");
                    supervise(&mut manager, &delivered, &shutdown).await;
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
    let _ = ingest_task.await;
    manager.stop().await;
}

/// Watch a running mediamtx until it exits, stalls or shutdown fires.
async fn supervise(
    manager: &mut MediamtxManager,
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
        let bytes = manager.inbound_bytes(MAIN_PATH).await;
        if wd.observe(bytes, delivered.get(), Instant::now()) == Verdict::Restart {
            tracing::warn!(bytes = ?bytes, "ground_mediamtx_inbound_stalled_while_delivering");
            return;
        }
    }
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
