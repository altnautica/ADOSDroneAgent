//! The parameterized daemon lifecycle: bind, serve, background tasks, shutdown.

use super::*;

/// The lifecycle, parameterized over the paths and the stop trigger so tests can
/// drive a real bring-up + shutdown against temp sockets without sending a
/// process signal.
///
/// Both listeners are bound up front so a bind clash (another process already
/// on the port, a stale socket) surfaces here rather than inside a spawned task.
pub async fn run_with_paths<F>(paths: DaemonPaths, shutdown: F) -> Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    // One live security posture, shared by the native credential check, the
    // proxied-auth gate, the CORS allow-list and the routes, so they always read
    // the same snapshot of `security:` (re-read when the file changes, the last
    // good copy kept across a bad edit).
    let security = Arc::new(ados_control_core::security_state::SecurityState::new(
        paths.config_path.clone(),
    ));
    // Publish the startup parse result so a malformed config surfaces on the
    // fleet Health view, not just in the log (per-service status sidecar).
    let startup_error = ados_control_core::config::config_snapshot(
        &paths.config_path,
        ados_control_core::config::CONFIG_CACHE_TTL,
    )
    .security
    .err();
    ados_config::write_config_status("control", startup_error.as_deref());
    // Where this front may be reached. An appliance serves the LAN, as every
    // shipped board does. A ground station on somebody's own computer answers
    // this machine only until its owner shares it from Mission Control: a
    // control API that appeared on the office Wi-Fi at install time is a
    // surprise, not a feature.
    let bind_scope = ados_control_core::serve::BindScope::for_host(
        ados_protocol::host_kind::read_host_kind(),
        share_on_lan(&paths.config_path),
    );
    tracing::info!(?bind_scope, "control front bind scope");
    let pairing = Arc::new(
        PairingState::with_path(paths.pairing_path.clone()).with_security(Arc::clone(&security)),
    );

    // The CPU load needs two samples, so the sampler starts before the first
    // status read asks for it.
    ados_control_core::hw_local::start_cpu_sampler();

    // The vehicle-state reader the status + telemetry routes project. Its
    // background task connects to the state socket and reconnects on EOF / an
    // absent socket; an idle agent (no socket) leaves the snapshot empty, which
    // the routes degrade to rather than fail. The handle stops it on shutdown.
    let (state_client, state_handle) = StateIpcClient::spawn(paths.state_socket.clone());
    // The battery health engine and the task that feeds it from the state
    // snapshot and the board-bound INA226 gauge at 2 Hz, hot-reloading the
    // `battery:` config block and recording each anomaly transition in the
    // logging store. Stopped with the readers.
    let (battery, battery_handle) = ados_control_core::battery::spawn(
        state_client.clone(),
        paths.config_path.clone(),
        paths.board_path.clone(),
    );
    // The swarm neighbour-table reader. Same posture as the state reader: it
    // reconnects on EOF / an absent socket, and a node not running the bus leaves
    // nothing published, which the routes degrade to. Spawned on EVERY profile — a
    // drone answering `/api/swarm/neighbors` with the ground station powered off is
    // the decentralization proof, so this is deliberately not profile-gated.
    let (swarm_client, swarm_handle) = SwarmIpcClient::spawn(paths.swarm_socket.clone());
    // The MAVLink command client the command route writes frames through. It
    // connects lazily on the first command and reuses the connection; an absent
    // socket (an idle agent) surfaces as a 503 at command time, not here.
    let mavlink_client = MavlinkIpcClient::new(paths.mavlink_socket.clone());
    // The logging-store query client the status route reads system health from.
    // Each call opens a short-lived connection; an unreachable store degrades the
    // health block to its zero default rather than failing the route.
    let logd_client = LogdQueryClient::new(paths.logd_query_socket.clone());
    // The on-disk paths the pairing routes read + write. The pairing-state file
    // is the same one the LAN-edge auth reader watches, so the gate and the
    // claim/unpair writers agree on one file.
    let pairing_paths = PairingPaths {
        config: paths.config_path.clone(),
        pairing_json: paths.pairing_path.clone(),
        wfb_key_dir: paths.wfb_key_dir.clone(),
        bind_state: paths.bind_state_path.clone(),
        profile_conf: paths.profile_conf_path.clone(),
        mesh_role: paths.mesh_role_path.clone(),
        relay_secret: paths.relay_secret_path.clone(),
    };
    // The dashboard-access PIN store, shared (one `Arc`) between the routes
    // (set/verify/clear/status) and the LAN-edge auth (which accepts a valid
    // dashboard session token as an alternative credential), so both read one
    // record.
    let dashboard_pin = Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
        paths.dashboard_pin_path.clone(),
    ));
    // The MCP-token store, shared (one `Arc`) between the `/api/mcp/*` routes and
    // the LAN-edge auth (which, behind the accept flag, verifies a scoped MCP
    // token as an alternative credential), so both read one record.
    let mcp_tokens = Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
        paths.mcp_token_path.clone(),
    ));
    let state = AppState::new(
        Arc::clone(&pairing),
        state_client,
        mavlink_client,
        logd_client,
        paths.board_path.clone(),
        pairing_paths.clone(),
        Arc::clone(&dashboard_pin),
        Arc::clone(&mcp_tokens),
    )
    .with_params_path(paths.params_path.clone())
    .with_node_paths(paths.node_paths())
    .with_bin_dir(paths.bin_dir.clone())
    .with_swarm(swarm_client)
    .with_battery(battery)
    .with_security(Arc::clone(&security));

    // The plugin event-bus export reader feeding the nav hub the
    // `/api/v1/nav/*` and `/api/v1/map/live` routes serve. Same posture as the
    // swarm reader: an absent plugin host leaves every kind `null`.
    let events_handle = ados_control_core::ipc::plugin_events_client::spawn(
        ados_control_core::ipc::default_events_socket(),
        ados_control_core::plugin_sidecar::plugin_socket_dir(),
        state.nav.clone(),
    );

    // The vision engine's depth broadcast feeding the nav kinds `depth` and
    // `surfaces`. An absent socket (vision off, no depth model) leaves both
    // `null`.
    let depth_handle = ados_control_core::ipc::vision_depth_client::spawn(
        ados_control_core::ipc::vision_depth_client::default_depth_socket(),
        state.nav.clone(),
    );

    // The AR scene producer: projects the mission, home and follow geometry
    // into the cameras a surface is watching (nav kind `ar`).
    let ar_task = ados_control_flight::ar::spawn(
        &paths.config_path,
        &paths.run_dir,
        state.state.clone(),
        state.nav.clone(),
        crate::routes::camera_config::load_roster,
    );

    // The pilot's state and obstacles into the nav hub (`pilot`, `obstacles`)
    // and the hub's view demand back to the pilot. On a ground station the
    // same socket is the relay of the linked drone's pilot.
    let pilot_task = tokio::spawn(ados_control_flight::routes::pilot::ingest::run(
        ados_control_flight::routes::pilot::pilot_socket(),
        state.nav.clone(),
    ));

    // The PIC / gamepad / Bluetooth writes are registered only on the profiles
    // whose unit table runs the daemons binding their command sockets
    // (ados-pic's pic.sock, ados-input's hid-cmd.sock: ground station and
    // visor). Resolved once at startup: the profile is fixed for the process.
    let profile = {
        let cfg = ados_control_core::config::PairingConfig::cached(&paths.config_path);
        ados_control_core::profile::current_profile_and_role_at(
            &cfg.agent.profile,
            &paths.profile_conf_path,
            &paths.mesh_role_path,
        )
        .0
    };
    let is_ground_station = profile == "ground-station";
    let hid_native = hid_daemons_run_on(&profile);

    // The Wi-Fi client routes talk to the Wi-Fi command socket on every profile.
    // Where the ados-net uplink daemon runs (ground station and visor; on a
    // personal computer only for its hotspot) it owns the
    // socket; every other node has no uplink daemon, so this process serves the
    // socket itself with the same Wi-Fi-client manager (the owner of the
    // station's advisory radio lock). The unit table decides which is which.
    if !ados_protocol::units::net_daemon_owns_wifi(
        &profile,
        ados_protocol::host_kind::read_host_kind(),
        ados_protocol::host_kind::hotspot_allowed(),
    ) {
        let sock = ados_control_core::network_write::wifi_cmd_sock();
        let runner: Arc<dyn ados_net::cmd::CmdRunner> = Arc::new(ados_net::cmd::TokioCmdRunner);
        let wifi = Arc::new(tokio::sync::Mutex::new(
            ados_net::managers::WifiClientManager::new(runner),
        ));
        // Re-binds on its own until it holds the socket; it lives as long as
        // the process.
        tokio::spawn(async move {
            ados_net::cmdsock::serve_wifi_client(
                wifi,
                &sock,
                ados_protocol::shutdown::Shutdown::new(),
            )
            .await;
        });
    }

    // Flight-controller identity reconciler: reports every minute whether this
    // aircraft's SYSID_THISMAV matches its fleet slot, and writes it only when
    // the operator switched the write on and the vehicle is disarmed. A ground
    // station drives no flight controller of its own, so it does not run one.
    if !is_ground_station {
        crate::routes::fc_identity::spawn_reconciler(state.clone());
    }

    // Radio restart onto a fleet address written to config (a slot the ground
    // station's registry issued, delivered by its reconciler): owed by the
    // config write, performed only while no armed aircraft rides the link (the
    // drone judges its own FC, a ground station the drone it relays). Drone and
    // ground station alike, each restarting its own radio unit.
    let vehicle_armed = ados_protocol::armed::judgement::VehicleArmed::default();
    if matches!(profile.as_str(), "drone" | "ground-station") {
        crate::routes::radio_fleet_apply::spawn_applier(
            state.clone(),
            vehicle_armed.clone(),
            is_ground_station,
        );
    }

    // Build the relay-proxy caller on ground-station-profile nodes only. The
    // proxy's AuxEgress talks to the radio's aux command socket; the response
    // listener binds the IPC socket that the ados-groundlink aux consumer
    // forwards Response frames to.
    let state = if is_ground_station {
        // The ground station's wfb_rx manager spawns `wfb_tx -p3` whose loopback
        // ingress is the aux transmit port. Connect directly to it rather than
        // going through the `radio-aux.sock` command socket, which does not
        // exist on the ground station (the radio lifecycle is managed by the
        // groundlink process, not the ados-radio command socket).
        //
        // Resolved from config rather than hardcoded: the port is
        // operator-settable, and a literal here silently stopped matching the
        // radio the moment anyone changed it. With several radio groups each
        // has an ingress of its own, and a call goes to its drone's group.
        //
        // Built without an eager open: the egress opens on its first send and
        // re-opens after any failed one, so a transmitter that is not up yet at
        // boot never costs the proxy or the reconcilers for the process life.
        let aux_tx = ados_config::aux_ports::AuxPorts::load()
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "aux_ports_config_invalid_using_defaults");
                ados_config::aux_ports::AuxPorts::default()
            })
            .tx;
        let aux_egress = ados_protocol::aux_egress::AuxEgress::uplink(
            ados_protocol::radio_groups::UplinkPorts::from_run_dir(
                &ados_protocol::paths::run_dir(),
                ados_protocol::radio_groups::BASE_CONTROL_PORT,
                aux_tx,
            ),
        );
        let proxy = Arc::new(ados_protocol::aux_rpc_proxy::AuxRpcProxy::new(aux_egress));
        // The listener spawns its own task, so wrapping the call in
        // another `tokio::spawn` only moved the cancel handle into a
        // future that dropped it immediately — nothing could ever
        // signal a shutdown, and the returned join handle went the same
        // way. Hold both on the router handle instead, so the shutdown
        // path this process will eventually grow has something to hold.
        let reader_cancel = Arc::new(tokio::sync::Notify::new());
        let reader_task = proxy.spawn_response_listener(
            ados_protocol::paths::aux_rpc_responses_sock(),
            Arc::clone(&reader_cancel),
        );
        let listener =
            ados_control_core::state::AuxResponseListener::new(reader_cancel, reader_task);
        // The fleet slot and enrolment reconcilers ride this proxy (and
        // its provisional twin, whose replies the listener above also answers).
        ados_control_gs::tasks::spawn_fleet_reconcilers(&proxy, paths.config_path.clone());
        let state = state
            .with_aux_rpc_proxy(proxy)
            .with_aux_response_listener(listener);
        // The fleet document, the video tiers and the detections fan-in.
        ados_control_gs::tasks::spawn_fleet_view(&state);
        state
    } else {
        state
    };

    // Peer device-id back-fill: the radio's hop supervisor latches the peer id it
    // learns from a verified presence beacon into `peer-backfill.json`, and until
    // now nothing read it — so an auto-bound rig's `paired_drone.device_id` was
    // null on every status read, across reboots. Runs on BOTH profiles: a drone
    // learns its ground station's id the same way, and the canonical key is
    // profile-agnostic. Idle once the config agrees.
    tokio::spawn(crate::routes::peer_backfill::run_peer_backfill_reconciler(
        paths.config_path.clone(),
        is_ground_station,
    ));

    // The channel a ground station moved this drone's radio to, saved so the
    // drone comes back up on it.
    if !is_ground_station {
        tokio::spawn(crate::routes::wfb_move::run_radio_home_keeper(
            paths.config_path.clone(),
        ));
    }

    // Link-quality history: sample the radio's status sidecar into the ring
    // `GET /api/wfb/history` serves when the store has no link metrics.
    tokio::spawn(crate::routes::wfb_history::run_sampler(
        paths.config_path.clone(),
        state.paths.run_dir.clone(),
    ));

    // The drone's own Wi-Fi link, which `GET /api/telemetry` tells the ground
    // station.
    if profile == "drone" {
        tokio::spawn(crate::routes::wifi_link::run_sampler());
    }

    // A node nobody has set up yet proposes its profile from the hardware.
    tokio::spawn(crate::routes::setup::detect::seed::seed_profile(
        state.clone(),
    ));

    // The posture lane's auth decision: the API-key + HMAC checks of the setup
    // routes and of every path outside the route table. It reads the configured
    // key + HMAC settings from the live security posture per request. Built once
    // and shared across all connections (it holds the replay-detector nonce
    // store).
    let proxied_auth = Arc::new(ados_control_core::proxy_auth::ProxiedAuth::live(
        Arc::clone(&security),
    ));

    // The Unix edge: the bare Router, no auth. The LAN edge: the same Router
    // wrapped with the rate-limit + auth layer keyed on the shared pairing
    // reader (so a route and the gate read one short-TTL-cached posture).
    let front = crate::front::FrontState::new(state).with_vehicle_armed(vehicle_armed);
    let unix_router = build_router(front.clone(), hid_native);
    let tcp_router = tcp_app(
        build_router(front, hid_native),
        Arc::clone(&pairing),
        Arc::clone(&proxied_auth),
        Arc::clone(&dashboard_pin),
        Arc::clone(&mcp_tokens),
        paths.config_path.clone(),
        security,
    );

    // Bind every listener up front so a bind failure surfaces here. The LAN front
    // binds an AF_INET and (best-effort) an AF_INET6 socket on the same port, so a
    // browser that resolves a `*.local` host to both A and AAAA records reaches
    // the front whichever family it tries first.
    let unix_listener = bind_unix(&paths.control_socket)
        .with_context(|| format!("bind control socket {}", paths.control_socket.display()))?;
    let tcp_listeners = bind_tcp(paths.control_tcp_port, bind_scope).await?;
    tracing::info!(
        socket = %paths.control_socket.display(),
        tcp_port = paths.control_tcp_port,
        tcp_listeners = tcp_listeners.len(),
        ?bind_scope,
        "control API listening"
    );

    // The tailnet HTTPS publish's loopback listener. Best-effort: a node where
    // the port is taken still serves its LAN front, and only the tailnet HTTPS
    // address is unavailable.
    let proxy_listener = match bind_proxy_protocol().await {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!(
                error = %e,
                addr = %ados_control_core::serve::PROXY_PROTOCOL_ADDR,
                "control proxy-protocol listener unavailable"
            );
            None
        }
    };

    // Each listener gets its own stop signal, all fanned from the single shutdown
    // future: the Unix edge plus one per LAN-front address family, plus the
    // tailnet HTTPS listener.
    let (unix_stop_tx, unix_stop_rx) = oneshot::channel::<()>();
    let mut tcp_stop_txs = Vec::with_capacity(tcp_listeners.len() + 1);
    let mut tcp_tasks = Vec::with_capacity(tcp_listeners.len() + 1);
    for listener in tcp_listeners {
        let (tx, rx) = oneshot::channel::<()>();
        tcp_stop_txs.push(tx);
        tcp_tasks.push(tokio::spawn(serve_tcp(listener, tcp_router.clone(), rx)));
    }
    if let Some(listener) = proxy_listener {
        let (tx, rx) = oneshot::channel::<()>();
        tcp_stop_txs.push(tx);
        tcp_tasks.push(tokio::spawn(serve_proxy_protocol(
            listener,
            tcp_router.clone(),
            rx,
        )));
    }

    // Restart the video service when the node's tailnet addresses change, so
    // WebRTC offers a candidate on the tailnet interface.
    tokio::spawn(crate::routes::remote_access::watch_tailnet_for_video());
    tokio::spawn(async move {
        shutdown.await;
        let _ = unix_stop_tx.send(());
        for tx in tcp_stop_txs {
            let _ = tx.send(());
        }
    });

    let unix = tokio::spawn(serve_unix(unix_listener, unix_router, unix_stop_rx));

    ados_service::notify::ready();

    // Run until the stop trigger fires, pinging the systemd watchdog in between
    // while the front answers.
    let watchdog = tokio::spawn(watchdog::run(
        WATCHDOG_PING_INTERVAL,
        paths.control_tcp_port,
        paths.control_socket.clone(),
    ));
    let _ = unix.await;
    for tcp in tcp_tasks {
        let _ = tcp.await;
    }
    watchdog.abort();
    ados_service::notify::stopping();

    // Stop the IPC readers before exiting so their tasks do not outlive the run.
    state_handle.shutdown().await;
    battery_handle.shutdown().await;
    swarm_handle.shutdown().await;
    events_handle.shutdown().await;
    depth_handle.shutdown().await;
    pilot_task.abort();
    if let Some(task) = ar_task {
        task.abort();
    }

    // tmpfs cleanup: a stale socket path confuses a probing reader on restart.
    let _ = std::fs::remove_file(&paths.control_socket);
    tracing::info!("control API stopped");
    Ok(())
}

/// Whether the operator has shared this host on the local network. Read through
/// the shared config snapshot, so a flip is honoured within
/// [`crate::config::CONFIG_CACHE_TTL`] on every reader that projects it.
fn share_on_lan(config_path: &std::path::Path) -> bool {
    ados_control_core::config::host_section(config_path).share_on_lan
}

/// Whether `profile` (wire or underscore form) runs the front-panel daemons
/// (`ados-pic`, `ados-input`) whose command sockets the HID writes reach.
fn hid_daemons_run_on(profile: &str) -> bool {
    let profile = profile.replace('-', "_");
    ["ados-pic", "ados-input"]
        .iter()
        .all(|unit| ados_protocol::units::find(unit).is_some_and(|u| u.on_profile(&profile)))
}

#[cfg(test)]
mod hid_gate_tests {
    use super::hid_daemons_run_on;

    #[test]
    fn hid_writes_are_native_where_the_panel_daemons_run() {
        assert!(hid_daemons_run_on("ground-station"));
        assert!(hid_daemons_run_on("ground_station"));
        assert!(hid_daemons_run_on("visor"));
        assert!(!hid_daemons_run_on("drone"));
        assert!(!hid_daemons_run_on("workstation"));
    }
}
