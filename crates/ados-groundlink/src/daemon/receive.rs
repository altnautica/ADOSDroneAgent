//! The direct receive manager's generation loop: resolve the adapters, bring
//! every WFB interface up, spawn the receive chain and its watchdogs, run the
//! generation to completion, tear down and respawn.
//!
//! One loop runs per radio group ([`crate::groups`]), each with its own
//! backend, receivers, transmitters and watchdogs. A loop reads and writes
//! nothing of another's: a lost adapter, a refused bring-up or a watchdog that
//! fires ends this group's generation and no other.

use super::generation::{
    first_drone, keep_receivers, served_drone, slot_set, spawn_link_telemetry,
};
use super::groups::AdapterDesk;
use super::*;
use crate::groups::GroupLane;
use ados_protocol::radio_groups::GroupState;
use ados_radio::session_epoch::KeyEpochs;

/// What one group's receive loop runs with.
pub(super) struct GroupLoop {
    pub(super) lane: GroupLane,
    pub(super) desk: Arc<AdapterDesk>,
    pub(super) presence: GsPresenceCache,
    /// Follows the drone's hops; `None` in a group that never leaves its
    /// channel.
    pub(super) hop_follower: Option<presence::HopFollower>,
    pub(super) aux_counters: crate::AuxCounters,
    pub(super) progress: MonitorProgress,
}

/// The receive manager's main loop: spawn a generation, run it to completion,
/// restart with bounded backoff. Every radio verb goes through `backend`.
/// `station` is the station's own config; the group's channel and ports are laid
/// over it at the top of every pass.
pub(super) async fn receive_loop(
    station: &WfbConfig,
    backend: &mut wfb_rx::DirectGroundBackend,
    run: GroupLoop,
) {
    let GroupLoop {
        lane,
        desk,
        presence: presence_cache,
        hop_follower,
        aux_counters,
        progress,
    } = run;
    let clock: Arc<dyn crate::watchdog::Clock> = Arc::new(SystemClock::default());
    // Every retune (acquirer sweep, hop follow) lands on all the group's adapters
    // at once, so the diversity receiver never splits across channels.
    let setter = backend.channel_setter();
    // Telemetry emitter for the per-generation receive-link samples shipped to
    // the logging daemon. Constructed once for the service lifetime; each
    // generation spawns a 1 Hz task that clones it. Best-effort and
    // non-blocking, like the drone-side radio emitter.
    let ingest = ados_protocol::logd::emitter::IngestEmitter::new("ados-groundlink");

    // When the unpaired sidecar was last refreshed. The gate polls every 5 s so a
    // key landing is picked up promptly, but the sidecar only needs to stay
    // fresh, not be rewritten twelve times a minute on a flash card.
    let mut unpaired_published: Option<std::time::Instant> = None;
    // Receivers respawned in place, over the service lifetime.
    let child_restarts = Arc::new(AtomicU32::new(0));
    loop {
        // One stamp per pass, before the pairing gate. Every arm below either
        // completes a pass and comes back here or is itself inside a generation
        // whose 1 s receiver tick stamps again, so a healthy service always feeds
        // the watchdog and a loop wedged inside any one stage does not.
        progress.mark();
        backend.manager_mut().run_as(station, &lane);
        let config = backend.manager().config().clone();
        let config = &config;
        // Pairing gate: without the rx key on disk there is nothing to receive.
        // (The Python side blocks here too; the pairing flow lands the key.)
        if !ados_link_model::keys::wfb_rx_key().exists() {
            tracing::info!(expected = %ados_link_model::keys::wfb_rx_key().display(), "ground_wfb_blocked_unpaired");
            // Say so on the sidecar too. This arm used to `continue` without
            // writing anything, so a ground station with no key published NOTHING
            // — and an unlinked pair had one half simply missing from every
            // surface but the journal.
            let due = unpaired_published
                .map(|t| t.elapsed() >= UNPAIRED_SIDECAR_REFRESH)
                .unwrap_or(true);
            lane.set_state(GroupState::Down, Some("No drone is paired.".into()));
            if due && lane.speaks_when_down() {
                wfb_rx::write_blocked_unpaired_sidecar(
                    &config.interface,
                    config.rendezvous_channel(),
                    config,
                    Some(&ingest),
                );
                unpaired_published = Some(std::time::Instant::now());
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        // Paired again: the next unpaired spell publishes immediately rather than
        // waiting out a refresh interval left over from the last one.
        unpaired_published = None;
        // Resolve the adapters. Honors an explicit `video.wfb.interface` pin
        // (moved to the front when it passes the gate); otherwise every
        // verified RTL injection adapter is used (the management wifi and the
        // operator's control path are excluded and monitor mode is proven),
        // with roles from `radio.adapters`. The desk shares them out between
        // the radio groups and never touches one another group runs on. The
        // direct role runs no mesh carrier, so no adapter is held back for it.
        let resolved = desk.resolve_for(&lane, backend, station).await;
        let config = backend.manager().config().clone();
        let config = &config;
        let plan = match resolved {
            crate::adapter_plan::Resolution::Ready(plan) => plan,
            crate::adapter_plan::Resolution::NoInjection(sel) => {
                // Injection setup did not establish. A slow USB link is the usual
                // cause, so keep the USB facts and publish a `no_injection`
                // sidecar carrying them: a stuck receive plane must self-report
                // WHY it is deaf rather than going silent while the run
                // loop retries.
                let adapter = wfb_rx::GsAdapterInfo {
                    backend: Some(backend.kind()),
                    ..wfb_rx::GsAdapterInfo::from(&sel)
                };
                backend.manager_mut().set_adapter(adapter.clone());
                lane.set_state(
                    GroupState::Down,
                    Some(format!("Adapter {} cannot transmit.", sel.ifname)),
                );
                if lane.speaks_when_down() {
                    wfb_rx::write_no_injection_sidecar(
                        &sel.ifname,
                        &adapter,
                        config.rendezvous_channel(),
                        config,
                        Some(&ingest),
                    );
                }
                tracing::warn!(
                    interface = %sel.ifname,
                    usb_speed_mbps = ?adapter.usb_speed_mbps,
                    usb_degraded = adapter.usb_degraded,
                    "ground_wfb_adapter_no_injection"
                );
                tokio::time::sleep(RETRY_INTERVAL).await;
                continue;
            }
            crate::adapter_plan::Resolution::NoAdapter => {
                backend
                    .manager_mut()
                    .set_adapter(wfb_rx::GsAdapterInfo::default());
                tracing::warn!(group = lane.id(), "ground_no_wfb_adapter_found");
                lane.set_state(GroupState::Down, Some("No adapter is plugged in.".into()));
                // Replace whatever the last generation published: an adapter
                // pulled mid-session must not leave `connected` on the sidecar.
                if lane.speaks_when_down() {
                    wfb_rx::write_no_adapter_sidecar(
                        &config.interface,
                        config.rendezvous_channel(),
                        config,
                        Some(&ingest),
                    );
                }
                tokio::time::sleep(RETRY_INTERVAL).await;
                continue;
            }
        };
        // Carry the transmit adapter's record (chipset, injection verdict, USB
        // link health) onto the manager, so every sidecar write reports the
        // adapter actually in use rather than a default.
        let adapter = wfb_rx::GsAdapterInfo {
            backend: Some(backend.kind()),
            ..wfb_rx::GsAdapterInfo::from(&plan.tx().adapter)
        };
        if adapter.usb_degraded {
            tracing::warn!(
                interface = %plan.tx().ifname(),
                usb_speed_mbps = ?adapter.usb_speed_mbps,
                "ground_wfb_adapter_usb_degraded: adapter on a slow USB link (needs 480 Mbps); RF may not be received"
            );
        }
        backend.manager_mut().set_adapter(adapter.clone());
        backend.manager_mut().set_plan(&plan);
        lane.set_state(GroupState::Starting, None);
        let interface = backend.manager().interface().to_string();
        // Stage boundary: the adapters are resolved. Stamped here as well as at
        // the top of the pass so the regulatory gate + monitor-mode + txpower
        // bring-up below — the longest legitimate single stage on this path —
        // cannot be mistaken for a wedge.
        progress.mark();

        // Bring the interfaces to receive-ready BEFORE the spawn, in the
        // kernel-required order: the backend records every WFB interface (so
        // the group setter retunes all of them and the shutdown path restores
        // each to managed mode), then runs the regulatory gate (set + verify the
        // domain, then assert the rendezvous channel is permitted and non-DFS,
        // both before monitor-mode bring-up so the home channel is never capped
        // to the startup domain's limits), monitor mode, TX power (brownout
        // guard on marginal USB hosts), and the rendezvous-home channel on every
        // WFB adapter. Re-applied each generation. On a strict-gate failure the
        // receive chain is NOT spawned on a capped radio: park in `reg_blocked`,
        // surface it, and retry with bounded backoff.
        if let Err(e) = backend.bring_up().await {
            let manager = backend.manager();
            // Surface the live domain vs the wanted one (the manager's snapshot
            // may be partial when the gate failed before reading it), so the panel
            // shows the actual regulatory conflict, not a configured-channel lie.
            let posture = manager.posture().cloned();
            let wanted = posture
                .as_ref()
                .map_or(wfb_rx::DEFAULT_REG_DOMAIN, |p| p.wanted_domain.as_str())
                .to_string();
            let status = ados_radio::adapter::read_reg_status(&wanted).await;
            let reg = wfb_rx::GsRegSnapshot {
                domain: status.domain,
                verified: status.verified,
                enabled_channels: manager.enabled_channels().iter().copied().collect(),
                posture,
            };
            lane.set_state(
                GroupState::Down,
                Some(format!(
                    "The regulatory domain does not permit channel {}.",
                    config.rendezvous_channel()
                )),
            );
            if lane.speaks_when_down() {
                wfb_rx::write_reg_blocked_sidecar(
                    &interface,
                    &adapter,
                    config.rendezvous_channel(),
                    config,
                    &reg,
                    e.reason_code(),
                    Some(&ingest),
                );
            }
            tokio::time::sleep(RETRY_INTERVAL).await;
            continue;
        }
        let manager = backend.manager();

        // Resolve this generation's fleet slots. The lowest registered slot is
        // the PRIMARY: its video receiver anchors the generation's liveness.
        // Every other slot (the other registered drones, and the provisional
        // slot an unissued drone transmits on) gets its own receivers on the
        // same adapters. The board orders them that way; re-sorting here would
        // make an empty provisional slot the primary.
        let Some(primary_slot) = first_drone(&lane, &progress).await else {
            continue;
        };
        let slots = slot_set(&lane);

        // Shared liveness state for this generation. The counter takes the
        // valid decodes of every video receiver, so a radio on the fleet's
        // channel reads as linked whichever drone is heard.
        let counter = SharedValidCounter::new();
        if let Some(follower) = &hop_follower {
            follower.set_valid_counter(counter.clone());
        }
        let links = SlotLinks::new(served_drone(&lane, primary_slot, &slots));
        backend.attach_planes(wfb_rx::GroundPlanes {
            valid: counter.clone(),
            links: links.clone(),
        });
        let zombie_kills = Arc::new(AtomicU32::new(0));
        // Live receive-health publish seam: the valid-packet watchdog writes its
        // reacquire-kill total + the valid-decode silence here, and the stats
        // reader pulls them onto the sidecar so the GS heartbeat carries the real
        // values instead of hardcoded zeros.
        let rx_health = wfb_rx::SharedRxHealth::new();

        // What the stats readers put on the sidecar beside the link block: the
        // rendezvous home, the regulatory snapshot the gate resolved, and the
        // resolved adapter facts, symmetric with the drone side.
        let ctx = Arc::new(StatsContext {
            lane: lane.clone(),
            counter: counter.clone(),
            links: links.clone(),
            clock: clock.clone(),
            interface: interface.clone(),
            radio: setter.clone(),
            channel: manager.channel(),
            rendezvous: manager.rendezvous_channel(),
            reg: manager.reg_snapshot().clone(),
            cfg: config.clone(),
            adapter: manager.adapter().clone(),
            plan: plan.clone(),
            health: rx_health.clone(),
            zombie_kills: zombie_kills.clone(),
            child_restarts: child_restarts.clone(),
            ingest: ingest.clone(),
            aux: aux_counters.clone(),
        });
        let mut receivers = match FleetReceivers::start(
            manager,
            ctx,
            primary_slot,
            &slots,
            std::time::Instant::now(),
        ) {
            Ok(receivers) => receivers,
            Err(e) => {
                tracing::error!(error = %e, slot = primary_slot, "ground_wfb_rx_failed_to_start");
                backend.detach_planes();
                tokio::time::sleep(RETRY_INTERVAL).await;
                continue;
            }
        };
        tracing::info!(
            fleet_id = manager.fleet_id(),
            group = lane.id(),
            channel = manager.channel(),
            primary_slot,
            slots = ?slots.slots,
            "ground_receive_chain_spawned"
        );

        // The two ground transmitters run unless the box stands by for a
        // phone holding the uplink; the uplink state decides, and a change of
        // it is applied inside the generation without touching a receiver.
        // The generation reports each ask it carried out, so a take is
        // confirmed only once this generation's own pair exited.
        let (mut gen_tx, mut asks) =
            super::uplink_tx::GenTx::attach(crate::uplink::uplink(), manager.ground_tx());
        if !gen_tx
            .apply(asks.first(), || manager.spawn_uplink_watcher())
            .await
        {
            backend.detach_planes();
            tokio::time::sleep(RETRY_INTERVAL).await;
            continue;
        }
        lane.set_state(GroupState::Up, None);
        lane.set_transmitting(gen_tx.is_running().then(|| manager.tx_epoch()));
        let rx_handle = receivers.primary_rx();

        // 1 Hz receive-link telemetry for this generation: ship the link's
        // RSSI / SNR / uncorrected-FEC (the uplink command radio, mirroring the
        // drone-side downlink video radio) and a lock/unlock event on a real
        // link-state transition. Aborted with the generation. Best-effort; an
        // absent logging daemon drops the samples without disturbing receive.
        let telemetry_task = spawn_link_telemetry(&ingest, &links);

        // 1 Hz link-quality feedback to every drone whose video is measured. A
        // drone cannot measure its own downlink, so its adaptive bitrate ladder
        // has no loss sample to step on; this station has one and reports it up
        // the aux uplink. Aborted with the generation, exactly like the telemetry
        // task, so a receive chain that is being torn down stops asserting a
        // link quality it is no longer measuring.
        let feedback_task =
            tokio::spawn(crate::link_feedback::run(links.clone(), config.aux_tx_port));

        // Zombie watchdog (stdout-silence).
        let mut zombie_task = tokio::spawn(wfb_rx::zombie_watchdog(
            rx_handle.clone(),
            receivers.primary_stdout_at(),
            clock.clone(),
            zombie_kills.clone(),
        ));

        // Valid-packet watchdog: owns a fresh acquirer, reads the shared counter
        // + presence cache, terminates the data RX on a genuine loss. It also
        // observes live video off the shared counter each poll (so a healthy
        // stream with a dropped peer beacon does not trip the teardown) and
        // mirrors its receive-health counters to the stats reader's sidecar.
        let mut watchdog = manager
            .build_watchdog(
                counter.clone(),
                Arc::new(presence_cache.of_group(lane.clone())),
                rx_handle.clone(),
                clock.clone(),
                setter.clone(),
                // The channel to try first after a restart, for a radio that
                // may leave its home.
                if lane.one_of_several() {
                    wfb_rx::no_hint()
                } else {
                    wfb_rx::default_hint()
                },
            )
            .with_health(rx_health.clone());
        let mut watchdog_task = tokio::spawn(async move {
            watchdog.run().await;
        });

        // The per-second supervision of the receivers. It returns, ending the
        // generation, only when the primary slot is released: a new primary has
        // to be chosen by a fresh generation.
        let keep = keep_receivers(&mut receivers, &links, &lane, primary_slot, &progress);
        tokio::pin!(keep);

        let outranked = uplink_outranked(counter.clone(), wfb_rx::ground_epochs());
        tokio::pin!(outranked);
        let mut reclaimed = false;
        // Adapters that were only shared out anew are there to be used.
        let mut at_once = false;

        // The generation ends when any of: the primary video receiver cannot be
        // kept up, the zombie watchdog kills it, the valid-packet watchdog
        // terminates it, a running ground transmitter stops producing bytes, the
        // primary slot leaves the fleet, or the group's adapters were shared out
        // anew. A change of the uplink state, and a request to transmit on a
        // newer session, are applied in place and the generation goes on.
        // `&mut` the watchdog handles so the arm that did NOT win is not
        // dropped-and-detached here — a dropped JoinHandle leaves the task
        // running, so the zombie + valid-packet watchdogs would pile up across
        // generations, each holding an acquirer + driving `iw` retunes against
        // the next generation's radio. They are aborted explicitly below.
        loop {
            tokio::select! {
                _ = wait_for_exit(rx_handle.clone()) => {
                    tracing::warn!("ground_wfb_rx_exited");
                    break;
                }
                _ = &mut zombie_task => break,
                _ = &mut watchdog_task => break,
                _ = gen_tx.wait_stall() => break,
                _ = &mut keep => break,
                _ = lane.until_dirty() => {
                    tracing::info!(group = lane.id(), "ground_group_adapters_changed");
                    at_once = true;
                    break;
                }
                _ = lane.until_raised() => {
                    tracing::info!(group = lane.id(), "ground_tx_restarting_for_a_moved_drone");
                    if !gen_tx.restart().await {
                        break;
                    }
                    lane.set_transmitting(gen_tx.is_running().then(|| manager.tx_epoch()));
                }
                _ = &mut outranked, if !reclaimed => {
                    reclaimed = true;
                    tracing::info!("ground_tx_restarting_above_the_drone_epoch");
                    if !gen_tx.restart().await {
                        break;
                    }
                    lane.set_transmitting(gen_tx.is_running().then(|| manager.tx_epoch()));
                }
                ask = asks.next() => {
                    // The sender is the process-wide uplink; it never drops.
                    let Some(ask) = ask else { break };
                    if !gen_tx.apply(ask, || manager.spawn_uplink_watcher()).await {
                        break;
                    }
                    lane.set_transmitting(gen_tx.is_running().then(|| manager.tx_epoch()));
                }
            }
        }

        // Tear down the generation's sub-tasks before respawning. The two
        // watchdog handles are aborted alongside the telemetry and feedback
        // tasks (an already-finished task's abort is a no-op), so no generation's
        // watchdog survives into the next, mirroring the air-side abort-siblings
        // discipline. Closing `gen_tx` stops both transmitters, waits until
        // both exited, and only then detaches the generation from the uplink,
        // so a take waiting on it is answered once nothing it ran transmits.
        zombie_task.abort();
        watchdog_task.abort();
        telemetry_task.abort();
        feedback_task.abort();
        lane.set_state(GroupState::Starting, None);
        gen_tx.close().await;
        backend.detach_planes();

        if !at_once {
            tokio::time::sleep(RETRY_INTERVAL).await;
        }
    }
}

/// Resolve when the first downlink this generation decodes runs above the
/// epoch the ground transmits on; park forever when it does not.
///
/// A drone claims its epoch above every uplink it ever accepted, so one ahead
/// of this box may be refusing it: another ground flew the drone since, and
/// this box's clock is behind. Judged once, at first contact. Later the drone
/// overtakes this box each time it restarts a transmitter, which says nothing
/// about what it accepts.
async fn uplink_outranked(valid: SharedValidCounter, epochs: KeyEpochs) {
    while valid.get() == 0 {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if !epochs.behind() {
        std::future::pending::<()>().await;
    }
}

/// Poll the primary video receiver until it is given up. One arm of the
/// generation's completion select.
pub(super) async fn wait_for_exit(rx: Arc<DataRxHandle>) {
    use crate::watchdog::RxProcess;
    loop {
        if !rx.is_running() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
