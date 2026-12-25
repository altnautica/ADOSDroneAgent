//! The systemd ground-station service: role dispatch (`--role`), the ground
//! media server unit (`--ground-video`), the mesh pairing and bring-up modes,
//! readiness, the watchdog keep-alive and the operator command socket.

use std::process::ExitCode;

use super::*;
use crate::{mesh, receiver, relay};

/// The cadence every role loop stamps its progress marker at, and therefore the
/// interval the systemd watchdog budget is derived from.
///
/// The ping is COUPLED to that marker rather than free-running, for the same
/// reason as the supervisor's: liveness for this unit is not "the process
/// exists" and not "the tokio runtime still schedules tasks". A wedged role loop
/// satisfies both while the receive plane, the channel acquirer and the hop
/// follower have all stopped — which is precisely the failure that previously
/// needed a power cycle or SSH, because the unit was `Type=simple` and nothing
/// could observe it. A free-running ping would reproduce that hole with a green
/// check on top.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(5);

/// How long a relay or receiver loop gets to wind down after a stop signal.
const ROLE_STOP_BUDGET: Duration = Duration::from_secs(10);

/// The run role the service dispatches on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Direct,
    Relay,
    Receiver,
}

impl Role {
    /// Parse a role token, returning `None` for anything that is not one of the
    /// three known values (so the caller can distinguish "unknown" from a real
    /// role and log accordingly).
    pub(super) fn from_token(token: &str) -> Option<Self> {
        match token {
            "direct" => Some(Self::Direct),
            "relay" => Some(Self::Relay),
            "receiver" => Some(Self::Receiver),
            _ => None,
        }
    }
}

/// The role this process runs, from its `--role <value>` / `--role=<value>`
/// argument. The unit decides the role, not the sentinel: a unit that ran
/// whatever role the sentinel named put a second plane on the adapter after a
/// reboot into another role. A missing or unknown value is a unit-file error,
/// so it fails loud instead of guessing.
fn resolve_role() -> Result<Role, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    resolve_role_from(&args)
}

/// Pure role-resolution core (test seam).
pub(super) fn resolve_role_from(args: &[String]) -> Result<Role, String> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let value = if arg == "--role" {
            it.next().map(String::as_str)
        } else {
            arg.strip_prefix("--role=")
        };
        if let Some(v) = value {
            return Role::from_token(v).ok_or_else(|| {
                format!("unknown --role {v:?}; expected direct, relay or receiver")
            });
        }
    }
    Err("--role is required: direct, relay or receiver".to_string())
}

/// Whether the role sentinel names this unit's role. A role unit started while
/// the node runs another role (pulled up with the supervisor at boot, kicked by
/// the installer, a stray `systemctl start`) must not touch the adapter the
/// other role's plane drives.
pub(super) fn sentinel_admits(unit_role: Role, sentinel: &str) -> bool {
    Role::from_token(sentinel) == Some(unit_role)
}

pub(super) fn init_logging() {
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
                .with(LogdLayer::new("ados-groundlink"))
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::registry()
        .with(EnvFilter::new(&filter))
        .with(tracing_subscriber::fmt::layer())
        .with(LogdLayer::new("ados-groundlink"))
        .try_init();
}

/// Whether this process runs the ground media server (`--ground-video`, the
/// `ados-mediamtx-gs` unit) instead of a receive-plane role.
pub(super) fn wants_ground_video(args: &[String]) -> bool {
    args.iter().any(|a| a == "--ground-video")
}

/// Run the ground mediamtx until a stop signal.
async fn run_ground_video() -> Result<()> {
    let mut stop = StopSignals::new()?;
    let shutdown = Shutdown::new();
    let run_dir = ados_protocol::paths::run_dir();
    let task = tokio::spawn(ground_video::run(shutdown.clone(), run_dir));
    let signal = stop.recv().await;
    tracing::info!(signal, "stop signal received");
    shutdown.trigger();
    let _ = task.await;
    Ok(())
}

/// Run the ground-station data-plane, the ground media server, the mesh
/// pairing service or the mesh bring-up to completion.
#[tokio::main]
pub async fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(mode) = services::service_mode(&args) {
        return services::run(mode).await;
    }
    match run_service().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:?}");
            ExitCode::FAILURE
        }
    }
}

async fn run_service() -> Result<()> {
    // The ground media server is its own unit and carries no role.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if wants_ground_video(&args) {
        init_logging();
        tracing::info!("ground media server starting");
        return run_ground_video().await;
    }

    init_logging();
    // Resolved before readiness: a unit started without a usable role must fail
    // its start, never report ready and run a guessed role on the adapter.
    let role = match resolve_role() {
        Ok(role) => role,
        Err(e) => {
            tracing::error!(error = %e, "ground-station data-plane has no role");
            anyhow::bail!(e);
        }
    };

    // Not this node's role: report ready (a notify unit that exits before READY
    // is a failed start) and exit 0, the status each role unit's
    // `RestartPreventExitStatus=0` never restarts.
    let sentinel = mesh::get_current_role();
    if !sentinel_admits(role, &sentinel) {
        tracing::info!(?role, sentinel = %sentinel, "role unit does not match the node role; exiting");
        ados_supervisor::sdnotify::ready();
        return Ok(());
    }

    // Publish this service's config-status sidecar so a malformed `ground_station:`
    // config block surfaces on the remote Health view, not just in the log. Read
    // once at startup; the role loops re-read the (unchanged) file as they consume
    // it. Best-effort — never blocks startup.
    crate::GroundStationConfig::publish_config_status(&ados_protocol::paths::config_path());

    // Tell systemd we are up (reuses the orchestrator's notify shim).
    ados_supervisor::sdnotify::ready();

    // The systemd watchdog keep-alive, fed only while the running role loop
    // keeps stamping progress. Each role marks it at its own stage boundaries;
    // see [`PROGRESS_INTERVAL`] for why the ping is coupled rather than free.
    let progress = ados_supervisor::sdnotify::MonitorProgress::new();
    ados_supervisor::sdnotify::spawn_watchdog_pinger(progress.clone(), PROGRESS_INTERVAL);

    let mut stop = StopSignals::new()?;

    // The operator command socket runs for the whole service lifetime in every
    // role: gateway-preference and WFB pair-key install / unpair are operator
    // on-demand actions the native front forwards here (it has no in-process
    // Python pair manager to call). Spawned before the role dispatch so it is
    // reachable regardless of which role loop runs below. Only the direct role
    // transmits for a fleet, so only it may hand the uplink to a phone.
    //
    // A failed bind (the run dir not there yet) is retried on the fixed
    // recovery cadence instead of leaving the commands dark for the process
    // life; only the first failure of a run of them is logged as a warning.
    let direct_role = matches!(role, Role::Direct);
    tokio::spawn(async move {
        // Honour ADOS_RUN_DIR so a redirected runtime layout (a non-root dev host
        // or a test) places the socket alongside the other run-dir sockets.
        let sock = crate::paths::run_path("groundlink-cmd.sock");
        let mut failing = false;
        loop {
            let error = match crate::cmdsock::serve(std::path::Path::new(&sock), direct_role).await
            {
                Err(e) => e.to_string(),
                Ok(()) => "serve loop returned".to_owned(),
            };
            if failing {
                tracing::debug!(error = %error, path = %sock, "groundlink command socket still down");
            } else {
                tracing::warn!(error = %error, path = %sock, "groundlink command socket exited");
                failing = true;
            }
            tokio::time::sleep(ados_protocol::ipc::supervise::RETRY_INTERVAL).await;
        }
    });

    match role {
        Role::Relay => {
            tracing::info!("ground-station relay role starting");
            run_relay_or_receiver(true, progress, &mut stop).await;
        }
        Role::Receiver => {
            tracing::info!("ground-station receiver role starting");
            run_relay_or_receiver(false, progress, &mut stop).await;
        }
        Role::Direct => {
            run_direct(progress, &mut stop, DirectHost::service()).await?;
        }
    }

    tracing::info!("ground-station data-plane stopping");
    Ok(())
}

/// Run the relay (`is_relay`) or receiver loop until a shutdown signal. The
/// chosen loop owns its own adapter detect + monitor-mode + mDNS + state file;
/// a SIGTERM/SIGINT fires the shared latching `Shutdown` so the loop tears down cleanly.
async fn run_relay_or_receiver(
    is_relay: bool,
    progress: ados_supervisor::sdnotify::MonitorProgress,
    stop: &mut StopSignals,
) {
    let shutdown = Shutdown::new();

    // Telemetry emitter for the relay/receiver branch: ships the mesh snapshot
    // and the relay/receiver state to the logging daemon as the durable read
    // source the REST layer reads back. Best-effort and non-blocking; the direct
    // path constructs its own inside the receive loop. A second instance in this
    // process is fine.
    let ingest = ados_protocol::logd::emitter::IngestEmitter::new("ados-groundlink");

    // Observability: publish the mesh snapshot (neighbors / gateways /
    // selected-gateway) so the REST layer + OLED see the fabric. This is the
    // same poll the direct path skips; the relay/receiver FEC supervision below
    // is independent of it.
    let role_label = if is_relay { "relay" } else { "receiver" };
    let mesh_cfg = crate::GroundStationConfig::load_from(&ados_protocol::paths::config_path()).mesh;
    let snap = mesh::MeshSnapshot::new(role_label, &mesh_cfg.bat_iface, &mesh_cfg.carrier);
    tokio::spawn(mesh::run_poll_loop(snap, Some(ingest.clone())));

    let mut role_task = {
        let shutdown = shutdown.clone();
        let ingest = Some(ingest.clone());
        tokio::spawn(async move {
            if is_relay {
                relay::run(shutdown, ingest, progress).await;
            } else {
                receiver::run(shutdown, ingest, progress).await;
            }
        })
    };
    tokio::select! {
        _ = &mut role_task => {}
        signal = stop.recv() => {
            tracing::info!(signal, "stop signal received");
            shutdown.trigger();
            // The loop stops its children, writes its down state and hands the
            // adapters back to the kernel; past this the exit kills the rest.
            if tokio::time::timeout(ROLE_STOP_BUDGET, &mut role_task).await.is_err() {
                tracing::warn!("role_loop_did_not_stop_in_time");
            }
        }
    }
}
