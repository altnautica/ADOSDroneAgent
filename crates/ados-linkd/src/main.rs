//! `ados-linkd` — the desktop ground link, run by Mission Control's desktop
//! app beside the radio driver daemon.
//!
//! ```text
//! ados-linkd [--mavlink <host:port>]     the link service
//! ados-linkd bind [--rekey]              bind a drone over the radio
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
//! bind takes the adapter), installs the keys, and prints one JSON line. The
//! drone gets the key this ground already holds, so the drones bound before
//! keep their link; `--rekey` replaces the key, which cuts them off. The line is
//! `{"paired": true, "drone_version", "fingerprint"}` or
//! `{"paired": false, "error"}`; the exit code is 0 only when paired.

mod args;
mod job;

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use ados_groundlink::daemon::{run_desktop, DirectHost};
use ados_link_model::config::{WfbConfig, FIRST_DRONE_SLOT};
use ados_link_model::fleet_key::{self, FleetKeypair, NoDroneHalf};
use ados_mavlink_router::aux_uplink::{self, AuxUplinkSender};
use ados_mavlink_router::fleet_lan::FleetLan;
use ados_protocol::mavlink_ingest::MavlinkIngest;
use ados_protocol::sidecar::read_fresh;
use args::Command;
use serde_json::Value;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match args::parse(&argv) {
        Ok(Command::WinJob { program, args }) => job::run(&program, &args),
        Ok(Command::Link { mavlink }) => run_link(mavlink),
        Ok(Command::Bind { rekey }) => run_bind(rekey),
        Err(e) => {
            eprintln!("ados-linkd: {e}");
            ExitCode::from(2)
        }
    }
}

/// Logging to standard error and the runtime; `None` when the runtime
/// cannot start.
fn runtime() -> Option<tokio::runtime::Runtime> {
    let filter = tracing_subscriber::EnvFilter::new(ados_protocol::log_filter::directives());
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

/// The keypair the next drone gets, `None` to generate one.
fn held_keys(rekey: bool) -> Result<Option<FleetKeypair>, String> {
    if rekey {
        return Ok(None);
    }
    fleet_key::in_use()
        .map_err(|e| format!("reading the radio key: {e}"))?
        .map_err(|NoDroneHalf| {
            "this computer's radio key came from another ground station; bind the drone there, \
             or replace the key with `ados-linkd bind --rekey`"
                .to_string()
        })
}

fn run_bind(rekey: bool) -> ExitCode {
    let Some(rt) = runtime() else {
        return ExitCode::from(2);
    };
    let bound = held_keys(rekey).and_then(|held| {
        rt.block_on(ados_radio::backend::userspace::plane_proc::bind::ground::run(held))
    });
    let installed = bound.and_then(|b| {
        let state = ados_groundlink::pair_state::install_bound_keys(&b.keys.gs, &b.keys.drone)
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
    // One drone, over the radio, and no fleet registry: it is the one heard.
    let lan = Arc::new(FleetLan::new(Arc::default()));
    tokio::spawn(follow_drone(lan.clone()));
    let uplink = aux_uplink::spawn(cfg.aux_tx_port, lan);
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

/// How often what the receive plane heard is read.
const FOLLOW_INTERVAL: Duration = Duration::from_secs(1);

/// Address the uplink to the drone this computer hears, which says who it is on
/// the auxiliary lane once a second. Until the first word nothing for it is sent;
/// one that goes quiet is kept.
async fn follow_drone(lan: Arc<FleetLan>) {
    let mut tick = tokio::time::interval(FOLLOW_INTERVAL);
    let mut following = None;
    loop {
        tick.tick().await;
        let now = std::time::SystemTime::now();
        let heard: Option<Value> = read_fresh("relayed-status", now).fresh();
        let Some(id) = heard.as_ref().and_then(newest_drone) else {
            continue;
        };
        if following.as_deref() != Some(id) {
            tracing::info!(device_id = id, "linkd_drone");
            // The receive plane hears no other slot without a registry.
            lan.set_only_drone(FIRST_DRONE_SLOT, id);
            following = Some(id.to_owned());
        }
    }
}

/// The device id of the drone heard last.
fn newest_drone(relayed: &Value) -> Option<&str> {
    let at = |peer: &Value| {
        let at = |key: &str| peer[key].as_f64().unwrap_or_default();
        at("status_at_unix").max(at("identity_at_unix"))
    };
    let peers = relayed["peers"].as_array()?;
    let newest = peers.iter().max_by(|a, b| at(a).total_cmp(&at(b)))?;
    newest["device_id"].as_str()
}

/// Frames the ground control station sends back go up the auxiliary uplink.
/// Only datagrams from the station's address are taken.
async fn uplink_loop(socket: Arc<tokio::net::UdpSocket>, gcs: SocketAddr, uplink: AuxUplinkSender) {
    let mut buf = vec![0u8; 2048];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, from)) if from == gcs => {
                uplink.send(&buf[..n], None);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drone_heard_last_is_the_one_commanded() {
        let doc = serde_json::json!({"peers": [
            {"device_id": "drone-0001", "identity_at_unix": 50.0, "status_at_unix": 9.0},
            {"device_id": "drone-0002", "status_at_unix": 60.0},
            {"device_id": "drone-0003", "identity_at_unix": 10.0},
        ]});
        assert_eq!(newest_drone(&doc), Some("drone-0002"));
        assert_eq!(newest_drone(&serde_json::json!({"peers": []})), None);
    }
}
