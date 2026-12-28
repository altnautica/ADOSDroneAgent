//! The standalone (`direct`) receive plane: service-wide presence, hop and aux
//! consumers around the receive loops, one per radio group.

use super::groups::{while_one_group, AdapterDesk, GroupsSetup};
#[cfg(unix)]
use super::lanes::unix_lanes;
use super::*;

use ados_protocol::mavlink_ingest::MavlinkIngest;

/// The application lane sink, its socket task and the pilot sink.
pub(super) type Lanes = (
    Option<Arc<dyn crate::aux_consumer::AppStreamSink>>,
    Option<tokio::task::JoinHandle<()>>,
    Option<Arc<dyn crate::aux_consumer::PilotStateSink>>,
);

/// What the hosting process supplies to the direct receive plane.
pub struct DirectHost {
    /// Where decoded drone MAVLink is republished: the router's socket in the
    /// ground-station service, a UDP peer in the desktop link service.
    pub mavlink: Arc<MavlinkIngest>,
}

impl DirectHost {
    /// The ground-station service's: the router's MAVLink ingest socket.
    pub fn service() -> Self {
        Self {
            mavlink: Arc::new(MavlinkIngest::at_default_path()),
        }
    }
}

/// The standalone (`direct`) receive plane.
pub(super) async fn run_direct(
    progress: MonitorProgress,
    stop: &mut StopSignals,
    host: DirectHost,
) -> Result<()> {
    let config = match wait_for_fleet_identity(&progress, stop).await {
        Some(c) => c,
        None => return Ok(()),
    };
    tracing::info!(
        channel = config.channel,
        band = %config.band,
        interface = %config.interface,
        fleet_id = config.fleet_id,
        "ground-station data-plane starting (direct role)"
    );

    // The fleet slots this ground station receives on, read once for the
    // service. The registry only changes at pair/unpair time, and both paths
    // restart this unit, so a service-scope read is the reconcile point for the
    // consumers that must hold a UDP bind for the whole service lifetime (the
    // presence listener and the per-slot aux consumers). The receive-chain
    // processes themselves are reconciled inside the generation loop, which is
    // free to churn them without dropping a bind.
    let service_slots = wfb_rx::fleet_slots(&FleetRegistry::load(std::path::Path::new(
        FLEET_REGISTRY_PATH,
    )));
    tracing::info!(slots = ?service_slots, "ground_fleet_slots");

    // The presence listen loop + cache run for the whole service lifetime (the
    // listener feeds the per-generation watchdog its peer-presence signal). The
    // emit loop runs service-wide too; both survive receive-plane restarts.
    //
    // The listener runs under a supervisor that re-binds with bounded backoff on
    // a fatal socket error and surfaces a restart counter on a GS sidecar, so a
    // listener fault never permanently freezes the watchdog's presence input.
    let presence_cache = GsPresenceCache::new();
    // The first radio group's adapter cell, written by its backend's bring-up
    // once its receive loop resolves the adapters (transmit adapter first).
    // Created here (before the listener spawn) so the hop follower can retune
    // every adapter on a drone hop; the backend's shutdown also restores each
    // one to managed mode. Further groups get a cell and a backend of their own
    // when they start: hopping is off beside them.
    let radio_group: wfb_rx::RadioGroup = Arc::new(Mutex::new(Vec::new()));
    let kind = wfb_rx::select_ground_kind(&config);
    let backend = wfb_rx::ground_backend(&config, kind, radio_group.clone());
    let board = crate::groups::board();
    // The hop follower retunes the GS receive radios to a drone-announced
    // channel when its countdown expires, so a coordinated hop is a brief
    // retune rather than a blackout the valid-packet watchdog has to sweep out
    // of. It verifies each follow against the receive generation's valid-packet
    // counter, which the receive loop hands it per generation. The backend's
    // group setter keeps every receive adapter on the followed channel.
    let hop_follower = presence::HopFollower::new(backend.channel_setter(), radio_group.clone());
    tokio::spawn(presence::listen_supervisor(
        presence_cache.clone(),
        Some(hop_follower.clone()),
        service_slots.clone(),
    ));
    // Off the default fleet, a drone this ground auto-paired waits on the
    // default fleet's first slot until it is told its address; its beacons
    // arrive on their own port and are recorded for enrolment only, never as
    // the registered drone's presence.
    if wfb_rx::provisional_links(config.fleet_id).is_some() {
        tokio::spawn(presence::provisional_listen_supervisor(
            presence_cache.clone(),
        ));
    }
    {
        // The beacon's channel is a hint; the configured channel is a safe
        // service-wide source (the live channel the watchdog locks is surfaced
        // on the sidecar, not the beacon). Each of several radio groups names
        // its own, the one it never leaves.
        let beacon_channel = config.channel;
        tokio::spawn(presence::emit_loop(
            move || {
                // Beside others a group stays where it is, and the drones are
                // told not to look for another channel.
                let hopping_off = board.several();
                let targets = if hopping_off {
                    board.beacons()
                } else {
                    vec![(presence::PRESENCE_EMIT_PORT, beacon_channel)]
                };
                presence::Beacons {
                    targets,
                    hopping_off,
                }
            },
            presence::PRESENCE_CADENCE,
        ));
    }
    // The RadioCaps loop: advertise this station's radio and follow the
    // drone's data-plane width (userspace radio path; silent otherwise).
    // One radio group only: a group is 20 MHz wide, and a drone that hears no
    // advert keeps to that.
    {
        let (cache, radio) = (presence_cache.clone(), backend.manager().radio().clone());
        let width = config.data_width_mhz();
        let base = ados_link_model::hop::caps::BASELINE_WIDTH_MHZ.min(width);
        let narrowed = radio.clone();
        tokio::spawn(while_one_group(
            board,
            move || presence::caps_follow_loop(cache.clone(), radio.clone(), width),
            move || {
                let radio = narrowed.clone();
                async move {
                    radio.set_data_width(base).await;
                }
            },
        ));
    }
    // The survey adapter, when one is configured, measures channel activity.
    #[cfg(feature = "userspace-usb")]
    ados_radio::backend::userspace::survey::spawn_configured(
        ados_protocol::shutdown::Shutdown::new(),
    );
    // Keyed hopping: follow the drone's slot schedule while both ends run it.
    if config.keyed_hop() {
        let (cache, radio) = (presence_cache.clone(), backend.manager().radio().clone());
        let (setter, cell) = (backend.channel_setter(), radio_group.clone());
        let (hop_set, slot_ms) = (config.hop_set.clone(), config.hop_slot_ms);
        let home = config.rendezvous_channel();
        let stopped = presence_cache.clone();
        tokio::spawn(while_one_group(
            board,
            move || {
                presence::keyed_follow_loop(
                    cache.clone(),
                    radio.clone(),
                    setter.clone(),
                    cell.clone(),
                    hop_set.clone(),
                    slot_ms,
                    home,
                )
            },
            move || {
                // The groups' own generations put the radios on their channels.
                stopped.caps().set_keyed_active(false);
                std::future::ready(())
            },
        ));
    }
    // Export the GS-side hop-supervisor snapshot (band + hop-follow history) to
    // /run/ados/hop-supervisor.json so the REST layer + the on-box channel-hops
    // page read the same surface the Python listener produced. Service-wide, so
    // the history survives receive-plane restarts.
    {
        let hop_cache = presence_cache.clone();
        let band = config.band.clone();
        tokio::spawn(presence::hop_supervisor_persist_loop(hop_cache, band));
    }
    // Publish the decoded WFB peers (the drones this ground station relays) to
    // /run/ados/linked-peers.json so the heartbeat can surface `linkedPeers[]`
    // and a GCS paired to the ground node transitively enrols each drone as its
    // own node. Service-wide, so the list survives receive-plane restarts.
    tokio::spawn(presence::linked_peers_persist_loop(presence_cache.clone()));
    // The uplink's presence watcher and holder timer: idle while this box
    // transmits; while it stands by for a phone it hears the holder on the
    // ground link and takes the uplink back after the stale window. Bound once
    // for the service, like the presence listener.
    tokio::spawn(crate::uplink::watcher::run(crate::uplink::uplink()));

    // The auxiliary application lane's consumer. The receive chain decodes that
    // lane to a loopback port every generation, but the port is bound once for
    // the service: the generations respawn on link loss, and re-binding a UDP
    // port on that cadence risks losing the bind to its own lingering socket.
    // The counters live at service scope for the same reason and are handed to
    // each generation's stats reader, so the sidecar carries a running total
    // rather than one that resets whenever the video link blinks.
    //
    // Drone MAVLink arriving here is republished onto this node's own MAVLink
    // plane, so a ground control station connected to this ground station sees
    // the vehicle over the ports it already uses.
    //
    // Only one process may hold a UDP bind on the decoded aux port, so anything
    // that later wants a second reader of the lane on this node has to
    // demultiplex it once here and fan out in-process, not bind the port twice.
    let aux_counters = crate::AuxCounters::new();
    let aux_shutdown = Shutdown::new();
    // The relayed-node cache: status and identity frames the linked drone pushes
    // over the lane, held per device id with the age of each. Its sidecar is what
    // lets this node describe what it relays to an operator who is paired only
    // here, and it feeds the peer identity into the linked-peers surface.
    let aux_peers = crate::aux_peers::AuxPeerCache::new();
    // One consumer per registered slot: the receive plane decodes each drone's
    // aux lane to its own loopback egress, so a single bind would hear exactly
    // one drone and every other drone's MAVLink, relayed status and RPC
    // responses would land on a port nobody reads. They share the counters, the
    // peer cache, the MAVLink ingest and the RPC response ingest, all of which
    // are already keyed per device id, so the fleet reports as one aggregate.
    let mavlink_ingest = host.mavlink;
    // The hand-off to the local config-over-radio service. Shared by every slot:
    // config replies correlate by request id inside the tunnel, so one ingress
    // serves the whole fleet the same way the RPC response ingest does. Built
    // unconditionally and harmless when the channel is opted out — nothing is
    // bound to the ingress port then, so a frame is counted and dropped. A
    // malformed `radio.tunnel` is logged by the reader; the hand-off then
    // targets the default port, where the tunnel service binds too.
    let config_tunnel_ingest = Arc::new(
        ados_protocol::config_tunnel_ingest::ConfigTunnelIngest::new(
            ados_config::tunnel_ingress::ingress_port()
                .unwrap_or(ados_protocol::config_tunnel_ingest::DEFAULT_INGRESS_PORT),
        ),
    );
    // This node's own installed plugins and their contract versions, read once.
    // The identity consumer compares a peer's advertised inventory against this
    // so an upgrade-mixed pair (each half on a different plugin build) is
    // surfaced as a mismatch counter instead of silently disagreeing on the
    // plugin wire.
    #[cfg(unix)]
    let local_plugins: Arc<std::collections::HashMap<String, u16>> = Arc::new(
        ados_plugin_host::inventory::installed_contract_versions_default()
            .into_iter()
            .collect(),
    );
    // No plugin runtime off Unix: nothing installed to compare.
    #[cfg(not(unix))]
    let local_plugins: Arc<std::collections::HashMap<String, u16>> = Arc::default();
    #[cfg(unix)]
    let (app_stream, app_lane_task, pilot) =
        unix_lanes(&config, &aux_counters, &aux_peers, &aux_shutdown).await;
    // The plugin application lane and the pilot socket are Unix-socket
    // services; a host without them decodes the lane for MAVLink, status and
    // identity only.
    #[cfg(not(unix))]
    let (app_stream, app_lane_task, pilot): Lanes = (None, None, None);
    // The boxes of drones that reach this ground only over the radio.
    #[cfg(unix)]
    let detections: Option<Arc<dyn crate::aux_consumer::DetectionsSink>> =
        Some(crate::fleet_detections::start(aux_shutdown.clone()));
    #[cfg(not(unix))]
    let detections: Option<Arc<dyn crate::aux_consumer::DetectionsSink>> = None;
    let spawn_aux_consumer = {
        let aux_counters = aux_counters.clone();
        let aux_peers = aux_peers.clone();
        let aux_shutdown = aux_shutdown.clone();
        // One sink set for every slot: the destinations are process-wide, only
        // the listen port differs per slot.
        let sinks = crate::AuxSinksOwned {
            mavlink: mavlink_ingest.clone(),
            rpc_response: Some(ados_protocol::aux_rpc_proxy::AuxRpcResponseIngest::new(
                ados_protocol::paths::aux_rpc_responses_sock(),
            )),
            config_tunnel: Some(config_tunnel_ingest.clone()),
            app_stream,
            pilot,
            detections,
            local_plugins: Some(local_plugins.clone()),
        };
        move |lane: crate::AuxLane| -> tokio::task::JoinHandle<()> {
            let port = match lane {
                crate::AuxLane::Slot(slot) => wfb_rx::aux_rx_port(slot),
                crate::AuxLane::Provisional => ados_link_model::config::PROVISIONAL_AUX_RX_PORT,
            };
            tokio::spawn(crate::supervise_aux_consumer(
                lane,
                port,
                sinks.clone(),
                aux_counters.clone(),
                aux_peers.clone(),
                aux_shutdown.clone(),
            ))
        }
    };
    let aux_tasks: Arc<Mutex<std::collections::HashMap<u8, tokio::task::JoinHandle<()>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    {
        let mut bound = aux_tasks.lock().await;
        for &slot in &service_slots {
            bound.insert(slot, spawn_aux_consumer(crate::AuxLane::Slot(slot)));
        }
    }
    // Off the default fleet, the lane of a drone this ground auto-paired but
    // has not yet addressed: its own port, and a consumer that takes only its
    // relay answers, identity and status (its MAVLink is never republished as
    // one of this ground's aircraft). Bound for the service lifetime like the
    // slots'; a fleet id change restarts this unit.
    let provisional_aux = wfb_rx::provisional_links(config.fleet_id)
        .map(|_| spawn_aux_consumer(crate::AuxLane::Provisional));

    // A slot can be issued long after this service started. The pair route
    // deliberately skips re-installing the receive unit when the fleet key is
    // unchanged, which is exactly the normal case for the second and every
    // subsequent drone joining, so those pairings never reach a service restart.
    // The receive plane already reconciles its own processes on this cadence, so
    // without a matching reconcile here a late-joining drone got a `wfb_rx`
    // decoding its lane correctly onto a loopback port with nothing bound to it:
    // its MAVLink, relayed status and every RPC response fragment landed
    // nowhere, and a relay call to it timed out looking exactly like a dead
    // radio.
    //
    // Additive only. An existing consumer is never dropped, so the
    // whole-service-lifetime bind the initial read was written to guarantee is
    // preserved; re-binding a UDP port on the generation cadence is what that
    // design was avoiding. A released slot leaves its consumer parked on a port
    // no one transmits to, which costs nothing and keeps the bind warm if the
    // slot is later reissued.
    let aux_reconcile = {
        let aux_tasks = aux_tasks.clone();
        let spawn_aux_consumer = spawn_aux_consumer.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(FLEET_RECONCILE_INTERVAL);
            tick.tick().await; // the first tick completes immediately
            loop {
                tick.tick().await;
                let want = wfb_rx::fleet_slots(&FleetRegistry::load(std::path::Path::new(
                    FLEET_REGISTRY_PATH,
                )));
                let mut bound = aux_tasks.lock().await;
                let have: std::collections::BTreeSet<u8> = bound.keys().copied().collect();
                for slot in aux_slots_to_bind(&want, &have) {
                    bound.insert(slot, spawn_aux_consumer(crate::AuxLane::Slot(slot)));
                    tracing::info!(
                        slot,
                        port = wfb_rx::aux_rx_port(slot),
                        "ground_aux_consumer_spawned"
                    );
                }
            }
        })
    };
    let aux_peers_task = tokio::spawn(crate::aux_peers::persist_loop(
        aux_peers.clone(),
        Some(presence_cache.clone()),
        aux_shutdown.clone(),
    ));

    // The adapters are auto-detected inside the receive loops (config's
    // interface is often empty). Each group's backend records its own; on a
    // shutdown signal it restores each to managed mode, the mirror of the
    // drone-side teardown, so the kernel/NetworkManager can re-enumerate the
    // RTLs instead of finding them stranded in monitor mode after the unit
    // stops.

    // Run the receive loops until a shutdown signal arrives.
    let desk = Arc::new(AdapterDesk::new(
        board.clone(),
        ados_protocol::paths::config_path(),
        groups::channels::GROUP_CHANNELS_PATH.into(),
        config.rendezvous_channel(),
    ));
    GroupsSetup {
        config,
        kind,
        desk,
        presence: presence_cache,
        hop_follower,
        aux_counters,
    }
    .run(board.clone(), backend, progress, stop)
    .await;

    // The consumers self-stop on the shared signal; the aborts are no-ops for
    // any that already returned, and reap the ones on the path where no signal
    // fired.
    aux_shutdown.trigger();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Stop the reconciler before reaping, so it cannot spawn a fresh consumer
    // into the map while the shutdown path is draining it.
    aux_reconcile.abort();
    for t in aux_tasks.lock().await.values() {
        t.abort();
    }
    if let Some(t) = &provisional_aux {
        t.abort();
    }
    // The persister waits on the same latching signal and stops on its own;
    // the abort just reaps it without waiting out a write in progress.
    aux_peers_task.abort();
    if let Some(t) = app_lane_task {
        t.abort();
    }
    Ok(())
}

/// The registered slots that have no auxiliary consumer yet.
///
/// Additive by design: a slot that is bound but no longer registered is
/// deliberately left alone rather than torn down. Holding the UDP bind for the
/// whole service lifetime is what keeps a consumer from losing its port to its
/// own lingering socket, and a slot that is later reissued finds its reader
/// already warm.
pub(super) fn aux_slots_to_bind(want: &[u8], bound: &std::collections::BTreeSet<u8>) -> Vec<u8> {
    want.iter()
        .copied()
        .filter(|s| !bound.contains(s))
        .collect()
}

/// Block until `/etc/ados/config.yaml` carries a usable ground-station fleet
/// identity, then return the loaded config. `None` means a shutdown signal
/// arrived while parked.
///
/// A rejected identity is a hard refusal, not a defaulted value: a ground
/// station keyed to a drone slot would share a `channel_id` with that drone and
/// re-init its FEC session roughly once a second (the wfb-ng `Aggregator`
/// re-inits on every foreign session packet), which presents as unexplained
/// link loss rather than as a config fault. Parking and re-reading — rather
/// than exiting — means an identity written by the pair flow is picked up
/// without a service restart.
pub(super) async fn wait_for_fleet_identity(
    progress: &MonitorProgress,
    stop: &mut StopSignals,
) -> Option<WfbConfig> {
    let mut logged = false;
    loop {
        // Parked-and-re-reading is progress: this loop is doing exactly its job
        // on an unprovisioned node, and withholding the watchdog here would put
        // a box that is waiting to be paired into a restart loop.
        progress.mark();
        let config = WfbConfig::load_from(&ados_protocol::paths::config_path());
        let Some(err) = ados_link_model::config::fleet_identity_error(
            config.fleet_id,
            config.fleet_slot,
            /* is_ground_station = */ true,
        ) else {
            if logged {
                tracing::info!(
                    fleet_id = config.fleet_id,
                    fleet_slot = config.fleet_slot,
                    "ground_fleet_identity_recovered"
                );
                ados_config::write_config_status("ground_station", None);
            }
            return Some(config);
        };
        // Log + publish once per fault, not once per poll: the sidecar is
        // level-triggered and a 5 s log loop would bury the rest of the journal.
        if !logged {
            tracing::error!(
                fleet_id = config.fleet_id,
                fleet_slot = config.fleet_slot,
                reason = %err,
                "ground_fleet_identity_invalid: receive plane parked"
            );
            ados_config::write_config_status("ground_station", Some(&err.to_string()));
            logged = true;
        }
        tokio::select! {
            _ = stop.recv() => return None,
            _ = tokio::time::sleep(FLEET_RECONCILE_INTERVAL) => {}
        }
    }
}
