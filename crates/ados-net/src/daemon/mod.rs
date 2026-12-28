//! `ados-net` daemon — the ground-station uplink matrix.
//!
//! Wires the full uplink stack:
//!   - the priority-failover router FSM over the real ethernet + Wi-Fi-client
//!     managers (the HW-gated cellular slot stays a stub until the modem chunk),
//!   - the active-uplink sidecar (written inside the router's tick/switch),
//!   - the cellular data-cap tracker polling at 60 s, publishing threshold
//!     events on the router's bus,
//!   - the firewall reconciler that turns the share-uplink flag, the active
//!     uplink and the cap level into one consistent NAT + shaping state,
//!   - the cellular session reconciler, which re-dials on a fixed cadence
//!     whenever the operator wants the modem up and the session is not,
//!   - the hotspot (LAN side) on its own loop, every radio of which keeps
//!     running while this process restarts,
//!   - the USB-gadget tether manager, brought up at start and torn down on
//!     shutdown.
//!
//! On a computer somebody uses for everything else, the daemon is there for the
//! hotspot alone: it reads the uplinks to know where to share the internet from,
//! and leaves the routing table and the USB ports to their owner.
//!
//! Modeled on the `ados-supervisor` binary shape: journald logging on Linux with an
//! fmt fallback. The modem manager (zbus/AT, HW-gated) lands in the last chunk.

use std::collections::HashMap;
use std::sync::Arc;

use ados_protocol::armed::StateSocketProbe;
use ados_protocol::shutdown::Shutdown;
use ados_service::{notify, signals::StopSignals};
use anyhow::Result;
use tokio::sync::Mutex;

use crate::cmd::TokioCmdRunner;
use crate::data_cap::{DataCapTracker, SysfsUsageSource, DATA_CAP_INTERVAL};
use crate::managers::ap_guard::HOTSPOT_INTERVAL;
use crate::managers::{
    desired_modem_session, EthernetManager, HostapdManager, ModemConfig, ModemManager,
    ModemSession, SetupApGuard, UsbGadgetManager, WifiClientManager,
};
use crate::router::{failover, HostRoutes, IpRouteApplier, RouteApplier};
use crate::{run_firewall_reconciler, ShareUplinkFirewall, UplinkManager, UplinkRouter};

/// Cadence of the cellular session reconcile: how soon a failed dial or a
/// dropped session is retried.
const MODEM_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Wire the real ethernet + Wi-Fi-client + cellular modem managers. The modem
/// fills the `wwan0` slot; its `is_up` only reports kernel-iface liveness, so
/// the router never auto-connects it (bring-up is an explicit, config-gated
/// step in `main`). `usb0` has no manager (the FSM checks its sysfs carrier
/// directly). The `ModemManager` is returned separately too so `main` can gate
/// its bring-up on the sidecar.
fn build_managers(
    runner: Arc<TokioCmdRunner>,
    modem: Arc<ModemManager>,
) -> HashMap<String, Arc<dyn UplinkManager>> {
    // The wired port is resolved by driver on every read, so a NIC that
    // enumerates after startup is used without a restart.
    let mut m: HashMap<String, Arc<dyn UplinkManager>> = HashMap::new();
    m.insert(
        "eth0".to_string(),
        Arc::new(EthernetManager::new(runner.clone())),
    );
    m.insert(
        "wlan0_client".to_string(),
        Arc::new(WifiClientManager::new(runner.clone())),
    );
    m.insert("wwan0".to_string(), modem);
    m
}

/// The `ados-net` binary's entry point.
pub fn run() -> std::process::ExitCode {
    ados_service::exit_code(serve())
}

#[tokio::main]
async fn serve() -> Result<()> {
    ados_service::logging::init("ados-net");
    // First: until it is registered, a reload ends the process.
    let mut reload = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;

    let personal = ados_protocol::host_kind::read_host_kind().is_personal();
    let runner = Arc::new(TokioCmdRunner);
    let device_id = ados_protocol::identity::device_id(None);
    let priority = failover::load_priority(crate::paths::gs_uplink_json());
    tracing::info!(
        priority = ?priority,
        personal,
        "uplink router starting"
    );

    // Durable-store emitter: ships the active-uplink + data-cap snapshots to the
    // logging daemon's ingest socket alongside their sidecars, so a store-first
    // reader sees the daemon's truth even when the in-FastAPI-process view is
    // degraded. Best-effort; spawned on this runtime (must be in a runtime
    // context, which #[tokio::main] guarantees). Cloned freely — every clone
    // shares the one shipper channel.
    let emitter = ados_protocol::logd::emitter::IngestEmitter::new("ados-net");

    let modem = Arc::new(ModemManager::new());
    let routes: Arc<dyn RouteApplier> = if personal {
        Arc::new(HostRoutes::default())
    } else {
        Arc::new(IpRouteApplier::new())
    };
    let router = Arc::new(UplinkRouter::new_with_emitter(
        build_managers(runner.clone(), Arc::clone(&modem)),
        Some(priority),
        None,
        routes,
        emitter.clone(),
    ));

    // Cellular data-cap tracker: polls sysfs counters at 60 s and publishes
    // `data_cap_threshold` events on the router's bus (consumed by the firewall
    // reconciler below). The cap is the OPERATOR's configured cellular limit
    // from the modem sidecar; the poll task re-reads it so a later change takes
    // effect within one cycle without a restart.
    let modem_cfg_path = std::path::PathBuf::from(crate::paths::GS_MODEM_JSON);
    let startup_cap_gb = ModemConfig::load(&modem_cfg_path)
        .cap_gb
        .unwrap_or(crate::data_cap::DEFAULT_CAP_GB);
    let tracker = DataCapTracker::with_config(
        Arc::new(SysfsUsageSource::new()),
        router.bus(),
        startup_cap_gb,
        std::path::PathBuf::from(crate::data_cap::USAGE_STATE_PATH),
    )
    .with_emitter(emitter.clone());
    let initial_cap = tracker.classify();
    let data_cap = Arc::new(Mutex::new(tracker));

    // Firewall reconciler: one serialized owner of NAT, ip_forward and the
    // cellular shaping, driven by the share-uplink flag (re-read from the agent
    // config each pass), the router's active iface, the modem's metered iface
    // and the cap level. Subscribe BEFORE spawning so an event published right
    // after the spawn is not lost to the broadcast channel.
    let firewall = Arc::new(ShareUplinkFirewall::new(runner.clone()));
    let firewall_rx = router.bus().subscribe();
    let firewall_modem = Arc::clone(&modem);
    let firewall_task = tokio::spawn(run_firewall_reconciler(
        firewall_rx,
        Arc::clone(&router),
        Arc::clone(&firewall),
        || crate::UplinkConfig::load().share_uplink(),
        move || firewall_modem.cellular_iface(),
        initial_cap,
    ));

    let data_cap_task = {
        let data_cap = Arc::clone(&data_cap);
        let modem_cfg_path = modem_cfg_path.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(DATA_CAP_INTERVAL);
            let mut applied_cap_gb = startup_cap_gb;
            loop {
                tick.tick().await;
                // Pick up an operator cap change (PUT /network/modem) without a
                // daemon restart. Cheap: a small JSON read once per minute.
                let cap_gb = ModemConfig::load(&modem_cfg_path)
                    .cap_gb
                    .unwrap_or(crate::data_cap::DEFAULT_CAP_GB);
                let mut t = data_cap.lock().await;
                if cap_gb != applied_cap_gb {
                    t.set_cap(cap_gb);
                    applied_cap_gb = cap_gb;
                }
                t.check_month_reset();
                t.poll_once().await;
            }
        })
    };

    // Cellular session reconcile. The modem is HW-gated and DISABLED by
    // default: it is only dialed when the operator has written the config
    // sidecar and left `enabled` set, so a bare board never auto-dials. The
    // REST modem write path only PERSISTS the config; this loop re-reads it and
    // is level-triggered: while the operator wants the session up and it is
    // not (a failed dial, a SIM not yet registered, a carrier detach, a USB
    // re-enumeration), it dials again every pass. A disable tears down once.
    let modem_task = {
        let modem = Arc::clone(&modem);
        let modem_cfg_path = modem_cfg_path.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(MODEM_RECONCILE_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut torn_down = false;
            let mut last_connected: Option<bool> = None;
            loop {
                tick.tick().await;
                let config_present = modem_cfg_path.is_file();
                let cfg = modem.reload_config().await;
                match desired_modem_session(config_present, &cfg) {
                    ModemSession::Up => {
                        torn_down = false;
                        if modem.session_up().await {
                            continue;
                        }
                        // Read the live SIM IMSI so carrier-APN auto-detection
                        // works on the D-Bus path; the AT fallback reads
                        // AT+CIMI itself if D-Bus has none.
                        let imsi = modem.read_imsi().await;
                        let apn = modem.configured_apn().await;
                        let result = modem.bring_up(&apn, imsi.as_deref()).await;
                        let connected = result
                            .get("connected")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        if last_connected != Some(connected) {
                            tracing::info!(result = %result, "modem.reconcile_bring_up");
                        } else {
                            tracing::debug!(result = %result, "modem.reconcile_bring_up");
                        }
                        last_connected = Some(connected);
                    }
                    ModemSession::Down => {
                        if !torn_down {
                            let _ = modem.bring_down().await;
                            tracing::info!("modem.reconcile_bring_down");
                            torn_down = true;
                            last_connected = None;
                        }
                    }
                    ModemSession::Leave => {}
                }
            }
        })
    };

    // The hotspot, on its own loop: a wedged uplink probe must not keep a
    // returning adapter's drones waiting. The command socket shares the same
    // owner, so an operator's change and the loop never race each other.
    let hotspot = SetupApGuard::new(
        HostapdManager::new(&device_id, runner.clone()),
        StateSocketProbe::spawn(ados_protocol::paths::state_sock(), true),
    );
    hotspot.forget_stale_claim();
    let hotspot_task = {
        let hotspot = hotspot.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HOTSPOT_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    // A config write reloads the unit, to apply it at once.
                    _ = reload.recv() => tracing::info!("hotspot_config_reload"),
                }
                hotspot.tick().await;
            }
        })
    };

    // Operator uplink-matrix command socket. The REST `/network/*` write handlers
    // forward to this when the native daemon owns the uplink, so they never drive
    // `nmcli` / `hostapd` / `iptables` in-process and race the daemon's managers
    // for the radio + firewall. A dedicated WiFi-client instance owns the operator
    // join/forget/autoconnect actions; at steady state it is idle (holds no lock,
    // touches no nmcli), so it adds no management-link risk, and it shares the
    // `wlan0` advisory file lock + the real system state with the router's WiFi
    // manager so the two never both transition the radio. The AP / ethernet /
    // modem managers shared here are the same live instances the daemon already
    // owns (the modem) or a stateless-apply peer (ethernet), so the socket drives
    // the live system, not a parallel copy. The share-uplink op drives the same
    // firewall the uplink-switch consumer does, which serializes its applies, so
    // an operator toggle takes effect now instead of at the next uplink switch.
    let wifi_cmd = Arc::new(Mutex::new(WifiClientManager::new(runner.clone())));
    let eth_cmd = Arc::new(EthernetManager::new(runner.clone()));
    let cmdsock_task = {
        let state = crate::CmdState {
            wifi: Arc::clone(&wifi_cmd),
            hotspot: hotspot.clone(),
            ethernet: Arc::clone(&eth_cmd),
            modem: Arc::clone(&modem),
            firewall: Arc::clone(&firewall),
            router: Arc::clone(&router),
            data_cap: Arc::clone(&data_cap),
        };
        tokio::spawn(async move {
            // Runs until the task is aborted at shutdown.
            let sock = ados_protocol::paths::wifi_cmd_sock();
            crate::cmdsock::serve(state, &sock, Shutdown::new()).await;
        })
    };

    let mut usb_gadget = UsbGadgetManager::new();
    if !personal && usb_gadget.configfs_available() {
        if !usb_gadget.setup().await {
            tracing::warn!("usb_gadget_setup_incomplete");
        }
    } else {
        tracing::info!(personal, "usb_gadget_skipped");
    }

    notify::ready();

    // Health loop: tick now, then every HEALTH_INTERVAL, until SIGTERM/SIGINT.
    let mut stop = StopSignals::new()?;
    let mut interval = tokio::time::interval(crate::health::HEALTH_INTERVAL);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                router.tick().await;
                // Keep the tethered host's DHCP server alive on usb0.
                usb_gadget.supervise().await;
            }
            signal = stop.recv() => {
                tracing::info!(signal, "uplink router stopping");
                break;
            }
        }
    }

    // Graceful shutdown: flush the data-cap counter, bring the modem down (only
    // if it was dialed), tear down the gadget, and stop the background tasks.
    // The hotspot stays on the air: its radios are units of their own, stopped
    // with the agent, and the next start of this process adopts them. A restart
    // here must not drop every drone on it.
    hotspot_task.abort();
    data_cap_task.abort();
    modem_task.abort();
    data_cap.lock().await.flush();
    if modem.session_up().await {
        let _ = modem.bring_down().await;
    }
    usb_gadget.teardown().await;
    firewall_task.abort();
    cmdsock_task.abort();

    Ok(())
}
