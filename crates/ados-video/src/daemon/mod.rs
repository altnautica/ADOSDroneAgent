//! `ados-video` daemon entry.
//!
//! Resolves the agent video config, gates on the profile + mode (a
//! ground-station node or a `video.mode: disabled` rig exits cleanly with no
//! pipeline), wires the shutdown + camera-hotplug signals, cold-starts the
//! pipeline, and hands the orchestrator its run loop.

mod signals;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::service_notify::{self, LoopWatchdog};
use ados_protocol::shutdown::Shutdown;
use tokio::sync::Notify;

use crate::config::{AgentVideoConfig, CameraConfig};
use crate::orchestrator::VideoOrchestrator;

/// Directory the mediamtx config is written into.
const CONFIG_DIR: &str = "/etc/ados";

/// How long the encoder probe may take before the unit counts as stuck.
const PROBE_BUDGET: Duration = Duration::from_secs(120);

fn init_tracing() {
    use ados_protocol::logd::layer::LogdLayer;
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;

    let filter = ados_protocol::log_filter::directives();

    // The logd layer ships records to the logging daemon's ingest socket
    // alongside the primary sink; it is best-effort and never blocks the service.
    #[cfg(target_os = "linux")]
    {
        if let Ok(journald) = tracing_journald::layer() {
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .with(LogdLayer::new("ados-video"))
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::registry()
        .with(EnvFilter::new(&filter))
        .with(tracing_subscriber::fmt::layer())
        .with(LogdLayer::new("ados-video"))
        .try_init();
}

/// Run the `ados-video` daemon to completion.
pub fn run() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ados-video: failed to build tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run_async());
    // A stop during the encoder probe does not wait for the probe's tools.
    runtime.shutdown_background();
    ExitCode::SUCCESS
}

async fn run_async() {
    init_tracing();

    // First of all: a camera enumerating while the service starts signals
    // SIGUSR1, whose default action would end it.
    let shutdown = Shutdown::new();
    let camera_plugged = Arc::new(Notify::new());
    if let Err(e) = signals::install(shutdown.clone(), Arc::clone(&camera_plugged)) {
        tracing::error!(error = %e, "failed to install the signal handlers");
    }

    // Ready before the gates below: systemd reads an exit without it as a failed
    // start, and the idle exits are clean ones.
    service_notify::ready();
    let watchdog = LoopWatchdog::from_env(1);

    let config_path = ados_protocol::paths::config_path();
    let config = AgentVideoConfig::load_from(&config_path);
    let camera_cfg = CameraConfig::load_from(&config_path);
    tracing::info!(
        mode = %config.mode,
        profile = ?config.profile,
        sei_latency = config.wfb.sei_latency,
        "ados-video resolved config"
    );

    // GATE A: a ground-station node never runs the air-side pipeline.
    if config.is_ground_station() {
        tracing::info!("ados-video idle: ground-station profile has no air-side video pipeline");
        return;
    }
    // GATE B: an explicitly-disabled video mode runs no pipeline.
    if config.is_disabled() {
        tracing::info!("ados-video idle: video.mode is disabled");
        return;
    }

    // Probe the encoder environment on the blocking pool before constructing
    // the orchestrator: the probe shells `gst-inspect-1.0` up to three times
    // and is slow on a cold SBC page cache, so it must not run on a reactor
    // worker.
    let probing = watchdog.slow_stage(PROBE_BUDGET);
    let env = tokio::select! {
        env = crate::encoder::EncoderEnv::detect_async() => env,
        _ = shutdown.wait() => return,
    };
    drop(probing);
    let mut orch = VideoOrchestrator::new(config, camera_cfg, Path::new(CONFIG_DIR), env);
    orch.mediamtx
        .set_api_key_path(ados_protocol::mediamtx_api::key_path());
    orch.mediamtx
        .set_pairing_json(ados_protocol::pairing_posture::pairing_json_path());
    // A hotplug retries an error-state pipeline at once instead of on the next
    // tick.
    orch.camera_plugged = camera_plugged;
    orch.watchdog = watchdog;

    // The encoder command socket: the ONE cross-process entry point through
    // which the operator's hero choice (ados-control) and the adaptive-bitrate
    // ladder (ados-radio) retarget this encoder. Served before the cold start so
    // a promotion issued during startup is queued rather than refused.
    {
        let control = orch.encoder_control();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            crate::profile::serve(
                control,
                &ados_protocol::paths::video_encoder_sock(),
                shutdown,
            )
            .await;
        });
    }

    // Hero lease expiry: an abandoned lease reverts the encoder to its base
    // profile with no further request.
    tokio::spawn(crate::profile::lease::run_lease_expiry(
        orch.encoder_control(),
        shutdown.clone(),
    ));

    // Cold start. A failed start lands the orchestrator in Error; the run
    // loop's retry-from-error path then takes over (USB hotplug, late mediamtx,
    // etc.), so a cold-start failure is not fatal to the service.
    orch.start_stream().await;

    orch.run(shutdown).await;
}
