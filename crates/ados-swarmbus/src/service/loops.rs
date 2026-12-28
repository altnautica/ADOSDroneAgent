//! Receive, transmit, order and publish loops.

use super::*;

/// Fold every captured frame into the table, stamped on `clock`, until the
/// socket fails. Each beacon has the table published again, and new orders are
/// passed on at once.
pub(super) async fn recv_loop(
    bus: Arc<SwarmBus>,
    table: Arc<Mutex<NeighborTable>>,
    wakes: Arc<Wakes>,
    clock: InstantClock,
) {
    loop {
        match bus.recv_into(&table, &clock).await {
            Ok(Ingest::Rejected(reason)) => {
                tracing::trace!(?reason, "swarm frame rejected");
            }
            Ok(Ingest::Beacon(_)) => wakes.changed.notify_one(),
            Ok(Ingest::Orders(taken)) if taken.any() => {
                let (stopped, epoch) = {
                    let t = table.lock();
                    (t.orders().stopped(), t.orders().epoch())
                };
                tracing::info!(stopped, epoch, "swarm_orders_taken");
                wakes.changed.notify_one();
                wakes.ordered.notify_one();
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "swarm_radio_recv_failed");
                return;
            }
        }
    }
}

/// Broadcast this node's beacon at the jittered beacon rate on ADOS time.
/// Returns after [`TX_FAILURE_LIMIT`] consecutive injection failures so the
/// supervisor reopens the radio; an isolated failure (a full driver queue) is
/// only a dropped beacon.
pub(super) async fn transmit_loop(
    bus: Arc<SwarmBus>,
    slot: u8,
    table: Arc<Mutex<NeighborTable>>,
    state: SharedState,
    clock: InstantClock,
) {
    let started = clock.now();
    let mut failures = TxFailures::default();
    loop {
        // Fresh jitter every transmission, not once at startup: a fleet powered up
        // together must not stay in lockstep.
        clock.clock().sleep(beacon_delay(random_word())).await;
        // A snapshot whose ARRIVAL is older than the window is not this node's
        // state at all: the beacon carries only the slot. A live snapshot whose FC
        // POSITION FIX is older than the window keeps its armed, mode, full-video,
        // emergency and precedence readings but radiates no position, velocity or
        // GPS_OK, because every receiving drone dead-reckons those FORWARD from
        // the moment the beacon arrives: a frozen fix would read across the fleet
        // as a node still flying on a track it left behind.
        let held = state.lock().clone();
        let now = clock.now();
        if let Some(snapshot) = held.as_ref() {
            if !beacon_body(Some(snapshot), now).is_some_and(|(_, fix_trusted)| fix_trusted) {
                // Which age tripped, because they mean different faults: a
                // stalled router versus a live router publishing a dead fix.
                tracing::debug!(
                    arrival_age_ms =
                        now.saturating_duration_since(snapshot.received).as_millis() as u64,
                    fix_age_ms = fix_age(snapshot).map(|d| d.as_millis() as u64),
                    "swarm_beacon_own_state_stale"
                );
            }
        }
        // Sender uptime, truncated to 16 bits. It wraps every 65.5 s, which is far
        // longer than the staleness window it feeds.
        let seq_ms = now.saturating_duration_since(started).as_millis() as u16;
        let beacon =
            own_beacon(held.as_ref(), now, slot, seq_ms).with_orders(table.lock().orders());
        match bus.broadcast(&beacon).await {
            Ok(()) => {
                table.lock().record_tx();
                failures.record(true);
            }
            Err(e) => {
                tracing::debug!(error = %e, "swarm_beacon_tx_failed");
                if failures.record(false) {
                    tracing::warn!(
                        error = %e,
                        failures = TX_FAILURE_LIMIT,
                        "swarm_beacon_tx_failing"
                    );
                    return;
                }
            }
        }
    }
}

/// Broadcast the fleet orders this node holds: [`ORDER_BURST`] times in a row
/// when they were just issued or taken, then at the jittered beacon rate for as
/// long as [`NeighborTable::orders_due`] says somebody may lack them. Runs on
/// every node, the ground station included.
pub(super) async fn orders_loop(
    bus: Arc<SwarmBus>,
    table: Arc<Mutex<NeighborTable>>,
    wakes: Arc<Wakes>,
    clock: InstantClock,
) {
    let mut burst = 0;
    loop {
        // Jittered like a beacon, so nodes passing one order on do not transmit
        // over each other every time.
        let pause = beacon_delay(random_word()) / if burst > 0 { 8 } else { 1 };
        tokio::select! {
            _ = wakes.ordered.notified() => burst = ORDER_BURST,
            _ = clock.clock().sleep(pause) => {}
        }
        burst = u32::saturating_sub(burst, 1);
        let due = table.lock().orders_due(clock.now());
        if let Some(orders) = due {
            if let Err(e) = bus.send_orders(&orders).await {
                tracing::warn!(error = %e, "swarm_orders_tx_failed");
            }
        }
    }
}

/// Prune and publish the table when it changed, and at least at the beacon rate,
/// on ADOS time. The fleet registry is re-read every [`REGISTRY_REFRESH`] of wall
/// time.
pub(super) async fn publish_loop(
    cfg: SwarmBusConfig,
    table: Arc<Mutex<NeighborTable>>,
    state: SharedState,
    publisher: Arc<IpcBroadcast>,
    wakes: Arc<Wakes>,
    cancel: watch::Receiver<bool>,
    clock: InstantClock,
) {
    let mut device_ids = load_device_ids(Path::new(FLEET_REGISTRY_PATH));
    let mut last_registry_read = ados_time::steady();
    let mut tick = clock.clock().interval(BEACON_PERIOD);
    loop {
        tokio::select! {
            _ = cancelled(&cancel) => return,
            _ = tick.tick() => {}
            // The beacons that land together are published together.
            _ = wakes.changed.notified() => clock.clock().sleep(PUBLISH_GATHER).await,
        }
        if last_registry_read.elapsed() >= REGISTRY_REFRESH {
            device_ids = load_device_ids(Path::new(FLEET_REGISTRY_PATH));
            last_registry_read = ados_time::steady();
        }
        let now = clock.now();
        let own = (!cfg.is_ground_station())
            .then(|| own_report(state.lock().as_ref(), now, cfg.fleet_slot));
        let payload = {
            let mut guard = table.lock();
            // Prune before publishing so a consumer never sees an entry the table
            // has already decided is dead.
            guard.prune(now);
            guard.set_own(own);
            neighbors_payload(cfg.fleet_id, &guard, &device_ids, now)
        };
        publisher.broadcast(encode_line(&payload).into()).await;
    }
}
