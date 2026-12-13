//! `ados-linkd` — the desktop ground link, run by Mission Control's desktop
//! app beside the radio driver daemon.
//!
//! ```text
//! ados-linkd [--mavlink <host:port>]     the link service
//! ados-linkd bind                        bind a drone over the radio
//! ados-linkd win-job <program> [args]    run <program> in a kill-on-close job
//! ```
//!
//! The link service runs the ground receive plane over the radio driver (the
//! same plane a ground station runs, with presence, hop following and the
//! auxiliary lane), the ground media server (WHEP on `127.0.0.1:8889`), and
//! MAVLink to a local ground control station over UDP: decoded vehicle frames
//! go to `--mavlink` (default `127.0.0.1:14550`) and what the station sends
//! back goes up the auxiliary uplink. It parks until the node is paired.
//!
//! `bind` runs one bind as the ground (the link service must be stopped: the
//! bind takes the adapter), installs the keys, and prints one JSON line,
//! `{"paired": true, "drone_version", "fingerprint"}` or
//! `{"paired": false, "error"}`; the exit code is 0 only when paired.

mod args;
mod job;

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use ados_groundlink::daemon::{run_desktop, DirectHost};
use ados_mavlink_router::aux_uplink::{self, AuxUplinkSender};
use ados_protocol::mavlink_ingest::MavlinkIngest;
use ados_radio::config::WfbConfig;
use args::Command;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match args::parse(&argv) {
        Ok(Command::WinJob { program, args }) => job::run(&program, &args),
        Ok(Command::Link { mavlink }) => run_link(mavlink),
        Ok(Command::Bind) => run_bind(),
        Err(e) => {
            eprintln!("ados-linkd: {e}");
            ExitCode::from(2)
        }
    }
}

/// Logging to standard error and the runtime; `None` when the runtime
/// cannot start.
fn runtime() -> Option<tokio::runtime::Runtime> {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => Some(rt),
        Err(e) => {
            eprintln!("ados-linkd: runtime: {e}");
            None
        }
    }
}

fn run_bind() -> ExitCode {
    let Some(rt) = runtime() else {
        return ExitCode::from(2);
    };
    let bound = rt.block_on(ados_radio::backend::userspace::plane_proc::bind::ground::run());
    let installed = bound.and_then(|b| {
        let state = ados_groundlink::pair_state::install_bound_keys(
            &b.keys.gs.to_bytes(),
            &b.keys.drone.to_bytes(),
        )
        .map_err(|e| format!("installing the keys: {e:?}"))?;
        Ok((b.drone_version, state))
    });
    let report = match &installed {
        Ok((version, state)) => serde_json::json!({
            "paired": true,
            "drone_version": version,
            "fingerprint": state["fingerprint"],
        }),
        Err(e) => serde_json::json!({"paired": false, "error": e}),
    };
    println!("{report}");
    if installed.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_link(mavlink: SocketAddr) -> ExitCode {
    let Some(rt) = runtime() else {
        return ExitCode::from(2);
    };
    match rt.block_on(link(mavlink)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "linkd_failed");
            ExitCode::FAILURE
        }
    }
}

async fn link(mavlink: SocketAddr) -> anyhow::Result<()> {
    let socket = Arc::new(tokio::net::UdpSocket::bind(args::local_for(mavlink)).await?);
    let cfg = WfbConfig::load_from(&ados_protocol::paths::config_path());
    let uplink = aux_uplink::spawn(cfg.aux_tx_port);
    tokio::spawn(uplink_loop(socket.clone(), mavlink, uplink));
    tracing::info!(
        mavlink = %mavlink,
        config = %ados_protocol::paths::config_path().display(),
        run_dir = %ados_protocol::paths::run_dir().display(),
        "linkd_starting"
    );
    run_desktop(DirectHost {
        mavlink: Arc::new(MavlinkIngest::udp(socket, mavlink)),
    })
    .await
}

/// Frames the ground control station sends back go up the auxiliary uplink.
/// Only datagrams from the station's address are taken.
async fn uplink_loop(socket: Arc<tokio::net::UdpSocket>, gcs: SocketAddr, uplink: AuxUplinkSender) {
    let mut buf = vec![0u8; 2048];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, from)) if from == gcs => {
                uplink.send(&buf[..n]);
            }
            Ok(_) => {}
            Err(e) => {
                // A Windows UDP socket reports an unreachable earlier send as
                // a receive error; the socket stays usable.
                tracing::debug!(error = %e, "linkd_mavlink_recv_error");
            }
        }
    }
}
