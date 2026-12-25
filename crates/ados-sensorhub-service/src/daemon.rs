//! `ados-sensorhub` service body: logging, signals, config (re)load.
//!
//! SIGTERM/SIGINT stop the service; SIGHUP re-reads the config and restarts
//! the link. With `transport: auto` and no hub attached at start the service
//! exits 0: its unit is gated on the hub's presence, so there is nothing to
//! wait for.

use std::path::PathBuf;
use std::process::ExitCode;

use ados_protocol::shutdown::Shutdown;
use ados_service::signals;

use crate::config::HubConfig;
use crate::link::{has_target, run_link, LinkParams};
use crate::rig::{rig_path, Extrinsics};
use crate::session::Stop;

/// The binary's entry point.
pub fn run() -> ExitCode {
    ados_service::logging::init_stdout("ados-sensorhub");
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "tokio runtime failed to start");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(serve());
    ExitCode::SUCCESS
}

async fn serve() {
    let shutdown = Shutdown::new();
    let reload = signals::reload_requests();
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            signals::stop_requested().await;
            shutdown.trigger();
        });
    }
    let tty_root = PathBuf::from(ados_hal_probe::sensor_hub::TTY_CLASS_DIR);
    loop {
        let cfg = HubConfig::load_from(&ados_protocol::paths::config_path());
        if !has_target(&cfg.transport, &tty_root) {
            tracing::info!("no sensor hub attached and no transport configured; idle");
            return;
        }
        let params = LinkParams {
            cfg,
            tty_root: tty_root.clone(),
            ext: Extrinsics::load(&rig_path()),
            socket: ados_sensorbus::socket_path(),
            sidecar: crate::state::sidecar_path(),
        };
        tracing::info!("sensorhub_service_starting");
        match run_link(params, shutdown.clone(), reload.clone()).await {
            Stop::Shutdown => break,
            Stop::Reload => tracing::info!("sensorhub config reloaded"),
        }
    }
    tracing::info!("sensorhub_service_stopped");
}
