//! Per-generation helpers of the direct receive loop: the 1 Hz receive-link
//! telemetry task and the in-generation supervision of the fleet's receivers.

use std::time::Instant;

use super::*;
use crate::groups::GroupLane;
use ados_protocol::radio_groups::GroupState;

/// 1 Hz receive-link telemetry for one generation: ship the served link's RSSI / SNR /
/// uncorrected-FEC (the uplink command radio, mirroring the drone-side downlink
/// video radio) and a lock/unlock event on a real link-state transition.
/// Aborted with the generation. Best-effort; an absent logging daemon drops the
/// samples without disturbing receive. Silent in a radio group that does not
/// hold the shown drone: the series describe one link.
pub(super) fn spawn_link_telemetry(
    ingest: &ados_protocol::logd::emitter::IngestEmitter,
    links: &SlotLinks,
) -> tokio::task::JoinHandle<()> {
    let emitter = ingest.clone();
    let links = links.clone();
    tokio::spawn(async move {
        use ados_protocol::logd::{Fields, Level, Value};
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut prev_locked: Option<bool> = None;
        loop {
            tick.tick().await;
            if !links.publishes() {
                prev_locked = None;
                continue;
            }
            let stats = links.served(Instant::now());
            let rx_key_present = ados_link_model::keys::wfb_rx_key().exists();
            // A ground station is a receive end: it never injects the
            // video plane, so `tx_live` is false and the unverified
            // branch is structurally unreachable here. It proves the
            // link by its own decodes, which the stats above carry.
            let state = ados_link_model::link_state::derive_link_state(
                rx_key_present,
                false,
                &stats,
                false,
                false,
            );
            let mut tags = Fields::new();
            tags.insert("direction".to_string(), Value::from("uplink"));
            tags.insert("link".to_string(), Value::from("command"));
            emitter.emit_metric("link.rssi_dbm", stats.rssi_dbm, tags.clone());
            emitter.emit_metric("link.snr_db", stats.snr_db, tags.clone());
            emitter.emit_metric("link.fec_uncorrected", stats.fec_failed as f64, tags);
            let locked = state.is_locked();
            if prev_locked != Some(locked) {
                let mut detail = Fields::new();
                detail.insert("link".to_string(), Value::from("command"));
                detail.insert("state".to_string(), Value::from(state.as_str()));
                if locked {
                    emitter.emit_event("link.lock", Level::Info, detail);
                } else if prev_locked.is_some() {
                    emitter.emit_event("link.unlock", Level::Warn, detail);
                }
                prev_locked = Some(locked);
            }
        }
    })
}

/// The drone the group reports its link by: the station's shown drone when it is
/// on this group, else the generation's primary.
pub(super) fn served_drone(lane: &GroupLane, primary_slot: u8, set: &SlotSet) -> ServedDrone {
    match lane.board().shown() {
        Some((slot, device_id)) if set.slots.contains(&slot) => ServedDrone {
            slot,
            device_id: Some(device_id),
            shown: true,
        },
        shown => ServedDrone {
            slot: primary_slot,
            device_id: lane.board().device_in(primary_slot),
            // With no drone registered the station shows its listening slot.
            shown: shown.is_none(),
        },
    }
}

/// The slots `lane` receives on now.
pub(super) fn slot_set(lane: &GroupLane) -> SlotSet {
    let slots = lane.slots();
    let board = lane.board();
    let sought = board.sought_on(lane.id());
    SlotSet {
        registered: slots
            .iter()
            .copied()
            .filter(|s| !sought.contains(s) && board.device_in(*s).is_some())
            .collect(),
        slots: slots.into_iter().collect(),
        sought,
    }
}

/// Keep the generation's receivers: once a second, and at once when the groups
/// change, follow the registry and respawn whatever died, so pairing or moving
/// one drone never interrupts the others. Returns (ending the generation) only
/// when the PRIMARY slot is released.
pub(super) async fn keep_receivers(
    receivers: &mut FleetReceivers<'_>,
    links: &SlotLinks,
    lane: &GroupLane,
    primary_slot: u8,
    progress: &MonitorProgress,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut changed = lane.board().subscribe();
    loop {
        let timed = tokio::select! {
            _ = tick.tick() => true,
            // The board is process-wide and never dropped.
            _ = changed.changed() => false,
        };
        // Only the slots matter here: most changes are figures.
        changed.borrow_and_update();
        let now = Instant::now();
        let set = slot_set(lane);
        if !receivers.follow(&set, now) {
            return;
        }
        if timed {
            // The steady-state progress stamp. A healthy generation can hold
            // the select for hours, so without a stamp from inside it the
            // watchdog would conclude the loop had wedged and restart a
            // perfectly good receive plane.
            progress.mark();
            receivers
                .tick(served_drone(lane, primary_slot, &set), now)
                .await;
            lane.set_links(&links.measured(now));
        }
        lane.set_listening(receivers.listening());
    }
}

/// The slot the generation stands on. A group with no drone waits here, tuned
/// and silent, until one is registered on it, is about to move to it or is looked
/// for. `None`
/// when its adapters changed meanwhile.
pub(super) async fn first_drone(lane: &GroupLane, progress: &MonitorProgress) -> Option<u8> {
    let mut changed = lane.board().subscribe();
    loop {
        changed.borrow_and_update();
        if let Some(first) = lane.slots().first() {
            return Some(*first);
        }
        lane.set_state(GroupState::Idle, None);
        progress.mark();
        tokio::select! {
            _ = changed.changed() => {}
            _ = lane.until_dirty() => return None,
            // The registry is another process's to write.
            _ = tokio::time::sleep(IDLE_LOOK) => {}
        }
    }
}

/// How often a group with no drone reads the registry.
const IDLE_LOOK: Duration = Duration::from_secs(1);
