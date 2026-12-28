//! Daemon entry: resolves the agent profile, starts the gated services, then
//! drives a single serial loop over the monitor tick, hot-plug events, and the
//! shutdown signals. Owning the service state on one task means no lock is held
//! across a `systemctl` await.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use ados_service::{notify, progress, signals::StopSignals};
use anyhow::Result;
use tokio::sync::mpsc;

use crate::{
    auto_pair, bind, config::AgentConfig, hotplug, lifecycle::Supervisor, mac_pin, role,
    service_memory, sleep_guard, video_cmd,
};

const MONITOR_INTERVAL: Duration = Duration::from_secs(5);

/// Run the supervisor daemon to completion on a multi-threaded runtime.
pub fn run() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Error: {e:?}");
            return ExitCode::FAILURE;
        }
    };
    ados_service::exit_code(runtime.block_on(serve()))
}

async fn serve() -> Result<()> {
    ados_service::logging::init("ados-supervisor");

    // A card copied from another box takes an identity of its own here: before
    // the config is read, and before any service that would present the old one.
    crate::box_identity::check().await;

    let config = AgentConfig::load();
    tracing::info!(
        profile = %config.profile_wire,
        role = ?config.role,
        video_enabled = config.video_enabled,
        "resolved agent profile"
    );

    // Capture the bindable role before `config` is moved
    // into the supervisor, and a shutdown signal for the background tasks
    // (auto-pair).
    let auto_pair_role = bind::BindRole::parse(&config.profile_wire);
    // A ground station on somebody's own computer is the one combination that
    // takes a conditional sleep lock: the machine may sleep, but not mid-flight.
    let personal_ground_station = config.profile_wire == "ground_station"
        && ados_protocol::host_kind::read_host_kind().is_personal();
    let control_sock = config.run_dir.join(ados_protocol::paths::SUPERVISOR_SOCK);
    let joins_a_fleet = (config.profile_wire == "drone").then(|| config.run_dir.clone());
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // The bind orchestrator is shared between the monitor (which gates radio
    // auto-restart on a live bind) and the control socket task.
    let bind_orch = Arc::new(bind::orchestrator::BindOrchestrator::new());
    // A bind the previous process was killed in the middle of left its window
    // open (bind unit up, sentinel active): close it before the radio unit
    // starts.
    bind_orch.recover_interrupted().await;

    // Publish the board fingerprint sidecar (/run/ados/board.json) BEFORE any
    // service starts, so the first reader never sees an absent file. This is now
    // its ONLY writer: every Rust reader of the board's identity (the pairing
    // route's board field, the status route's board object, the offload
    // reconciler's npu_tops) depends on it, including on the zero-Python
    // headless profile; without it the board reads `unknown` and an NPU board
    // offloads detection it could run onboard. Best-effort: a run dir that is not yet writable is
    // logged and self-heals on the next start.
    match ados_hal_probe::board_sidecar::publish() {
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not publish the board fingerprint sidecar"),
    }

    // The hot-plug baseline is what is present BEFORE the startup hardware
    // pass: a device that enumerates after that pass looked (a USB camera whose
    // driver registers a second into boot) is then an edge the poller acts on,
    // instead of part of a baseline taken later that hides it until a replug.
    let hotplug_baseline = hotplug::snapshot();
    let mut supervisor = Supervisor::new(config, bind_orch.clone());
    supervisor.start().await;

    // Reconcile the RTL8812EU operating-region driver options from the configured
    // posture (unrestricted by default). Idempotent: writes the modprobe options
    // file only when the resolved posture changed it. The reload is deferred at
    // start (a fresh module load picks up the on-disk options regardless), so this
    // never races the auto-pair/bind that follows.
    crate::rtl_modprobe::reconcile_from_config(false);

    // Tell systemd we are up (no-op off Linux / outside a notify unit). Plugin
    // units are ordered after this unit, so they start now: everything they
    // read at start, the capture-storage sidecar included, is published by
    // `start()` above.
    notify::ready();

    // Keep the systemd watchdog fed ONLY while the monitor pass keeps making
    // progress. The pass stamps progress at every stage boundary and every
    // subprocess it shells is separately bounded (`oscmd`), so a slow-but-
    // advancing recovery pass stays healthy while a genuinely wedged pass stops
    // stamping, the pings stop, `WatchdogSec` expires and systemd restarts the
    // unit. An always-on ticker would instead hold the unit `active` forever
    // with death-detection, auto-restart and hot-plug handling all dead.
    progress::spawn_watchdog_pinger(supervisor.progress(), MONITOR_INTERVAL);

    // Cross-process trigger seam: the REST front and the Python role manager
    // forward bind start/cancel/status and ground-station role changes here over
    // the control socket. Always served (cheap). The socket lives under the run dir,
    // honouring `ADOS_RUN_DIR` (the same override the sibling daemons read) so a
    // rootless per-user install lands it under `$HOME/.ados/run` instead of the
    // root-owned `/run/ados`. Role changes come back to this loop on
    // `role_rx`: the loop owns the service table a transition drives.
    let (role_tx, mut role_rx) = mpsc::channel::<role::RoleRequest>(4);
    {
        let bind_orch = bind_orch.clone();
        tokio::spawn(async move { bind::control::serve(bind_orch, role_tx, &control_sock).await });
    }

    // Video-source command socket: the plugin host forwards `video.source.set`
    // here (a camera/pod driver auto-configuring its feeds); the supervisor is
    // the privileged config-write + restart authority. Always served (cheap,
    // like the bind control socket); a plugin only reaches it with the granted
    // video-source capability, and only a drone with a video pipeline uses it.
    tokio::spawn(video_cmd::run(shutdown_rx.clone()));

    // Local-radio auto-pair: drive the first-boot bind in-process. Bindable
    // role only; the orchestrator is shared so a manual / REST bind still
    // mutexes.
    if let Some(role) = auto_pair_role {
        let orch = bind_orch.clone();
        let shutdown = shutdown_rx.clone();
        tokio::spawn(auto_pair::run(orch, role, shutdown));
    }

    // Zero-touch fleet join: take the join file an operator left on the boot
    // partition, join the ground station's hotspot and register there, and tell
    // it whenever this drone's address or key changes.
    if let Some(run_dir) = joins_a_fleet {
        tokio::spawn(crate::fleet_join::run(
            run_dir,
            bind_orch.clone(),
            shutdown_rx.clone(),
        ));
    }

    // Stable-MAC reconciler: pin a deterministic MAC on any onboard adapter
    // that randomizes its address each boot (no efuse MAC), so the box stops
    // churning its IP. Runs on every profile; inert when no such adapter exists.
    // Writes a next-boot .link only — never touches the live interface.
    //
    // Skipped on a personal computer: this machine's adapters are the owner's,
    // and a pinned MAC on a laptop that is also used elsewhere is a surprise
    // (captive portals and per-network DHCP leases both follow the MAC).
    if supervisor.manages_host_devices() {
        tokio::spawn(mac_pin::run(shutdown_rx.clone()));
    } else {
        tracing::info!("personal computer: leaving the host's own adapters alone");
        // Its one job in return: keep the machine awake only while a drone link
        // is actually live, so the display can sleep the rest of the time.
        if personal_ground_station {
            tokio::spawn(sleep_guard::run(shutdown_rx.clone()));
        }
    }

    // Per-service memory sampler: scan /proc on a steady cadence, group PSS by
    // each ados unit's cgroup, and ship one metric per unit to the logging
    // daemon so the durable store carries the per-service memory series. The API
    // route reads the latest sample back from the store with its own live scan
    // as the fallback. Best-effort; never touches service orchestration.
    tokio::spawn(service_memory::run(shutdown_rx.clone()));

    // Tailscale state publisher: rewrites the tailscale-status sidecar every ten
    // seconds for the control API, the operator surfaces and the tailnet trust
    // rule. Cheap on a node without Tailscale (one PATH lookup).
    tokio::spawn(crate::tailscale_status::run(shutdown_rx.clone()));

    // Auxiliary-lane status publisher: push this node's compact status and
    // identity over the radio's auxiliary lane, so a ground station relaying it
    // can describe it to an operator paired only to the ground station. The
    // radio link carries no IP, so the node cannot be asked; it states.
    // Rate-limited, bounded, and silent once the lane is refused, so it can
    // never disturb video.
    tokio::spawn(crate::aux_status::run(shutdown_rx.clone()));

    // Hot-plug poller runs on its own task and only forwards device-class
    // transitions; the supervisor state stays owned by this loop.
    let (tx, mut rx) = mpsc::channel(32);
    tokio::spawn(hotplug::run(tx, hotplug::poll_interval(), hotplug_baseline));

    let mut tick = tokio::time::interval(MONITOR_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut stop = StopSignals::new()?;

    // A stop signal must not wait for a pass to finish: a pass can run the USB
    // rehome, the janitor and dozens of bounded systemctl calls, which together
    // can outlast systemd's stop timeout and end in a SIGKILL. Every unit of
    // in-flight work therefore races the signals.
    let stopped_by = loop {
        tokio::select! {
            _ = tick.tick() => {
                // Feeds the watchdog as a side effect: `monitor_pass` stamps the
                // progress marker the ticker reads at every stage boundary.
                tokio::select! {
                    _ = supervisor.monitor_pass() => {}
                    s = stop.recv() => break s,
                }
            }
            Some(kind) = rx.recv() => {
                tokio::select! {
                    _ = supervisor.handle_hotplug(kind) => {}
                    s = stop.recv() => break s,
                }
            }
            Some(req) = role_rx.recv() => {
                tokio::select! {
                    _ = supervisor.handle_role_request(req) => {}
                    s = stop.recv() => break s,
                }
            }
            s = stop.recv() => break s,
        }
    };
    tracing::info!(signal = stopped_by, "received stop signal");

    // Stop the background tasks (auto-pair). The agent's units keep running:
    // they belong to `ados.target`, not to this process, so a supervisor that
    // goes down or restarts in flight leaves the links up.
    let _ = shutdown_tx.send(true);
    Ok(())
}
