//! The daemon entry for the `ados-control` binary.
//!
//! The runnable daemon. Binds the trusted local Unix socket and the LAN TCP
//! port, serves the shared `/api/*` (+ `/healthz`) Router on each, and shuts
//! down cleanly on `SIGTERM`/`SIGINT`. It answers the agent's control API with
//! no Python runtime.
//!
//! Modeled on the sibling daemons: journald logging on Linux with an fmt
//! fallback off Linux or outside a journald unit, and systemd readiness notify.
//! The binary is functional but ships dark — no supervisor registration and no
//! systemd unit enable it yet, so it has no effect at the install layer until
//! that wiring lands. The crate is inert.
//!
//! `ados-control --apply-config-side-effects <old.yaml>` is a one-shot mode for
//! the other config writers: it compares `<old.yaml>` (the document before a
//! write) with the config now on disk, applies the config side effects (enable
//! markers and unit kicks), prints the report as JSON and exits.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tokio::sync::oneshot;

use crate::routes::build_router;
use ados_control_core::auth::PairingState;
use ados_control_core::ipc::logd_client::{default_logd_socket, LogdQueryClient};
use ados_control_core::ipc::mavlink_client::{default_mavlink_socket, MavlinkIpcClient};
use ados_control_core::ipc::state_client::{default_state_socket, StateIpcClient};
use ados_control_core::ipc::swarm_client::{default_swarm_socket, SwarmIpcClient};
use ados_control_core::serve::{
    bind_proxy_protocol, bind_tcp, bind_unix, serve_proxy_protocol, serve_tcp, serve_unix, tcp_app,
    unix_app,
};
use ados_control_core::state::{AppState, PairingPaths};

mod signals;
mod startup;
mod tasks;
mod watchdog;

use signals::*;
pub use startup::{DaemonPaths, WATCHDOG_PING_INTERVAL};
pub use tasks::run_with_paths;

/// The one-shot side-effect mode's flag.
const APPLY_SIDE_EFFECTS_FLAG: &str = "--apply-config-side-effects";

/// Apply the side effects of a write from `old_path` to the node's config.
fn apply_config_side_effects(old_path: &Path) -> Result<()> {
    let new_path = &ados_protocol::paths::config_path();
    let read = |path: &Path| {
        ados_config::schema::read_document(path)
            .map(Option::unwrap_or_default)
            .map_err(|e| anyhow!("{}: {e}", path.display()))
    };
    let old = read(old_path)?;
    let new = read(new_path)?;
    let etc_dir = new_path.parent().unwrap_or(Path::new("/etc/ados"));
    let report = ados_config::side_effects::apply(&old, &new, etc_dir, &run_command);
    println!(
        "{}",
        serde_json::to_string(&report).context("serialising the report")?
    );
    Ok(())
}

/// Run one side-effect command for its exit status (output discarded). Every
/// command is a `systemctl --no-block` call, so it returns promptly; the
/// bound only keeps a wedged systemd from hanging this one-shot CLI mode.
fn run_command(program: &str, args: &[&str]) -> bool {
    ados_proc::Cmd::new(program)
        .args(args)
        .run_blocking(std::time::Duration::from_secs(30))
        .success()
}

fn init_logging() {
    let filter = ados_protocol::log_filter::directives();

    #[cfg(target_os = "linux")]
    {
        use tracing_subscriber::prelude::*;
        use tracing_subscriber::EnvFilter;
        if let Ok(journald) = tracing_journald::layer() {
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(&filter))
        .try_init();
}

/// The binary's entry: run the daemon (or the one-shot side-effect mode) and
/// map the outcome to the process exit code.
pub fn run() -> std::process::ExitCode {
    match serve() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn serve() -> Result<()> {
    init_logging();
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some(APPLY_SIDE_EFFECTS_FLAG) {
        let old = args
            .next()
            .ok_or_else(|| anyhow!("{APPLY_SIDE_EFFECTS_FLAG} needs the previous config path"))?;
        return apply_config_side_effects(Path::new(&old));
    }
    tracing::info!(
        socket = %ados_control_core::paths::control_socket().display(),
        "control API starting"
    );
    match crate::run_daemon().await {
        Ok(()) => {
            tracing::info!("control API exited cleanly");
            Ok(())
        }
        Err(e) => {
            tracing::error!(error = %e, "control API fatal error");
            Err(e)
        }
    }
}

/// Run the daemon to completion: publish the node's `_ados._tcp` record while
/// `discovery.mdns_enabled` is on, bind both listeners, serve the shared Router on each, wait for `SIGTERM`/
/// `SIGINT`, shut down cleanly. The production entry.
///
/// The mDNS advert lives here rather than inside [`run_with_paths`] because it
/// is a property of the PROCESS, not of the lifecycle: one real node publishes
/// one record on the host's multicast group, while `run_with_paths` is the
/// parameterized form a test drives dozens of times concurrently against temp
/// sockets. A record is published only by a daemon that will actually answer
/// `/api/pairing/*` on the advertised port, and it is withdrawn before the
/// process exits.
pub async fn run_daemon() -> Result<()> {
    let paths = DaemonPaths::default();
    // `_ados._tcp`, on EVERY profile. The GCS Add-a-Node card browses this
    // service and probes whatever answers; without it a fresh drone or ground
    // station never appears in the discovered list and the operator has to
    // know and type a hostname. The SRV target is the same resolvable name
    // `/api/pairing/info` reports as `mdns_host`.
    //
    // Not on a ground station running on somebody's own computer with sharing
    // off: that front answers loopback only, so advertising it would put a node
    // in the fleet's discovered list whose pairing front nothing else can reach.
    let advertise = ados_control_core::serve::BindScope::for_host(
        ados_protocol::host_kind::read_host_kind(),
        ados_control_core::config::host_section(&paths.config_path).share_on_lan,
    ) == ados_control_core::serve::BindScope::All;
    let stop = ados_protocol::shutdown::Shutdown::new();
    let advert = if advertise {
        let config = paths.config_path.clone();
        let pairing = ados_control_core::state::PairingPaths {
            config: paths.config_path.clone(),
            pairing_json: paths.pairing_path.clone(),
            wfb_key_dir: paths.wfb_key_dir.clone(),
            bind_state: paths.bind_state_path.clone(),
            profile_conf: paths.profile_conf_path.clone(),
            mesh_role: paths.mesh_role_path.clone(),
            relay_secret: paths.relay_secret_path.clone(),
        };
        let board = paths.board_path.clone();
        let port = paths.control_tcp_port;
        Some(tokio::spawn(crate::mdns::switch::follow(
            move || ados_control_core::config::mdns_enabled(&config),
            move || crate::mdns::advertise(&pairing, board.clone(), port),
            stop.clone(),
        )))
    } else {
        tracing::info!("loopback-only front: not advertising on the network");
        None
    };
    let result = run_with_paths(paths, shutdown_signal()).await;
    // Withdraw before exiting, so a GCS browsing mid-shutdown does not list a
    // node whose pairing front has already stopped answering.
    stop.trigger();
    if let Some(advert) = advert {
        let _ = advert.await;
    }
    result
}
