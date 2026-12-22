//! `ados-swarmbus` entry point: the decentralized swarm state bus.
//!
//! Resolves the fleet identity, idles on an unassigned one, refuses to run on a
//! wrong one, then runs the receive / transmit / publish loops until SIGTERM or
//! SIGINT.
//!
//! The identity gate is the one hard failure here. A drone left on the ground
//! station's slot 0, or two drones sharing a slot, thrashes the wfb-ng FEC decoder
//! roughly once a second — which presents as unexplained link loss, not as a
//! configuration error. So neither ever radiates. A drone that simply has not
//! been given a slot yet (every fresh install) exits 0 and stays idle until the
//! config changes; a misprovisioned one exits non-zero: a `failed` unit is a
//! diagnosable state, an aircraft quietly jamming its own fleet is not.

use std::path::Path;

use crate::config::{Startup, SwarmBusConfig};
use tokio::sync::watch;

fn init_tracing() {
    use ados_protocol::logd::layer::LogdLayer;
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;

    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());

    // The logd layer ships records to the logging daemon's ingest socket alongside
    // the primary sink; it is best-effort and never blocks the service.
    #[cfg(target_os = "linux")]
    {
        if let Ok(journald) = tracing_journald::layer() {
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .with(LogdLayer::new("ados-swarmbus"))
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::registry()
        .with(EnvFilter::new(&filter))
        .with(tracing_subscriber::fmt::layer())
        .with(LogdLayer::new("ados-swarmbus"))
        .try_init();
}

/// The `ados-swarmbus` binary's entry point.
pub fn run() -> std::process::ExitCode {
    serve();
    std::process::ExitCode::SUCCESS
}

#[tokio::main]
async fn serve() {
    init_tracing();

    let config_path = ados_protocol::paths::config_path();
    let config =
        SwarmBusConfig::load_from(&config_path, Path::new(ados_radio::config::PROFILE_CONF));
    tracing::info!(
        fleet_id = config.fleet_id,
        fleet_slot = config.fleet_slot,
        ground_station = config.is_ground_station(),
        "ados-swarmbus resolved config"
    );

    match config.startup() {
        Startup::Run => {}
        Startup::Unprovisioned(reason) => {
            // Nothing to run, not a failure: exit 0 so the unit settles idle
            // (RestartPreventExitStatus=0) and the supervisor parks it. The
            // supervisor starts it again when the agent config changes, which
            // is how a fleet slot arrives.
            tracing::info!(
                reason = %reason,
                "ados-swarmbus idle: this node has no fleet slot yet and does not \
                 radiate; the bus starts once one is assigned"
            );
            return;
        }
        Startup::Refuse(err) => {
            tracing::error!(
                error = %err,
                "ados-swarmbus refusing to start: a duplicate or misprovisioned fleet slot \
                 thrashes the wfb-ng FEC decoder and presents as unexplained link loss"
            );
            std::process::exit(1);
        }
    }

    // ADOS time: the simulator's feed on `simulation.clock_feed` + 4 on a node
    // configured for `simulation.clock: sim`, wall otherwise.
    let gate = ados_config::simulation::read_gate(&config_path);
    let clock = match ados_time::from_config(&gate, ados_time::FeedPeer::Swarmbus) {
        Ok(c) => ados_time::InstantClock::new(c),
        Err(e) => {
            tracing::error!(error = %e, "swarmbus_sim_clock_bind_failed");
            std::process::exit(1);
        }
    };
    tracing::info!(clock = clock.clock().source(), "ados-swarmbus clock");

    let (cancel, cancel_rx) = watch::channel(false);
    notify_ready();
    tracing::info!("ados-swarmbus ready");

    let mut handle = tokio::spawn(crate::run(config, clock, cancel_rx));

    // Exit on a signal, or if the service loop ends unexpectedly. It only returns on
    // `cancel`, so an early finish means the daemon is alive-but-dead; surface it
    // with a non-zero exit so systemd's Restart=always recovers it rather than
    // leaving a running unit that carries no beacons.
    tokio::select! {
        _ = wait_for_shutdown() => {
            tracing::info!("ados-swarmbus stopping");
            // Latched: the service stops even if it has not reached its own
            // await point yet.
            let _ = cancel.send(true);
            let _ = handle.await;
        }
        res = &mut handle => {
            tracing::error!(result = ?res, "ados-swarmbus service loop exited unexpectedly");
            std::process::exit(1);
        }
    }
}

/// Tell systemd the service is up, so `Type=notify` units downstream of it order
/// correctly. A no-op off Linux and when the notify socket is absent.
fn notify_ready() {
    #[cfg(target_os = "linux")]
    {
        let _ = sd_notify::notify(&[sd_notify::NotifyState::Ready]);
    }
}

/// Resolve when the service receives SIGTERM or SIGINT.
async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return,
        };
        let mut int = match signal(SignalKind::interrupt()) {
            Ok(s) => s,
            Err(_) => return,
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
