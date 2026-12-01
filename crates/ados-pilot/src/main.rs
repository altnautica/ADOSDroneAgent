//! `ados-pilot` service entry point.

use ados_pilot::config::Settings;
use ados_pilot::runtime::Daemon;

#[tokio::main]
async fn main() {
    {
        use ados_protocol::logd::layer::LogdLayer;
        use tracing_subscriber::prelude::*;
        let filter =
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(tracing_subscriber::fmt::layer())
            .with(LogdLayer::new("ados-pilot"))
            .try_init();
    }
    let path = ados_protocol::paths::config_path();
    let settings = Settings::load(&path);
    tracing::info!(
        control_mode = settings.control.mode.as_str(),
        profile = ?settings.pilot.profile,
        avoid = ?settings.pilot.avoid,
        "pilot_service_starting"
    );
    // ADOS time: the simulator's feed on a node configured for
    // `simulation.clock: sim`, wall otherwise.
    let gate = ados_config::simulation::read_gate(&path);
    let clock = match ados_time::from_config(&gate, ados_time::FeedPeer::Pilot) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "pilot_sim_clock_bind_failed");
            std::process::exit(1);
        }
    };
    let mut daemon = Daemon::new(settings, path);
    daemon.clock = clock;
    // Under `simulation.clock_mode: lockstep` the core is a participant of
    // the barrier the simulator waits on at each grant.
    daemon.lockstep = ados_time::lockstep_socket(&gate, &ados_protocol::paths::run_dir());
    let setup = ados_pilot::setup::service::start(&daemon);
    let persister = daemon.persister.clone();
    let run = daemon.run(Some(setup));
    let failed = tokio::select! {
        r = run => match r {
            Err(e) => {
                tracing::error!(error = %e, "pilot_service_failed");
                true
            }
            Ok(()) => false,
        },
        _ = shutdown() => {
            tracing::info!("pilot_service_stopping");
            false
        }
    };
    // Write any setting still queued before the process ends.
    if let Err(e) = tokio::task::spawn_blocking(move || persister.flush()).await {
        tracing::warn!(error = %e, "pilot_config_persist_failed");
    }
    if failed {
        std::process::exit(1);
    }
}

#[cfg(unix)]
async fn shutdown() {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(not(unix))]
async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}
