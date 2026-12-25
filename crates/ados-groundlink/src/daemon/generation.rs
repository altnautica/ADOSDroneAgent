//! Per-generation helpers of the direct receive loop: the 1 Hz receive-link
//! telemetry task and the in-generation supervision of the fleet's receivers.

use std::path::Path;
use std::time::Instant;

use super::*;

/// 1 Hz receive-link telemetry for one generation: ship the served link's RSSI / SNR /
/// uncorrected-FEC (the uplink command radio, mirroring the drone-side downlink
/// video radio) and a lock/unlock event on a real link-state transition.
/// Aborted with the generation. Best-effort; an absent logging daemon drops the
/// samples without disturbing receive.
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
            let stats = links.served(Instant::now());
            let rx_key_present = ados_radio::paths::wfb_rx_key().exists();
            // A ground station is a receive end: it never injects the
            // video plane, so `tx_live` is false and the unverified
            // branch is structurally unreachable here. It proves the
            // link by its own decodes, which the stats above carry.
            let state = ados_radio::link_state::derive_link_state(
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

/// The drone whose video the fan-out serves right now: the published hero
/// while it is registered, otherwise the drone in `primary_slot`.
pub(super) fn served_drone(
    primary_slot: u8,
    hero_path: &Path,
    registry_path: &Path,
) -> ServedDrone {
    let slot = fanout::resolve_fanout_slot(primary_slot, hero_path, registry_path);
    ServedDrone {
        slot,
        device_id: FleetRegistry::load(registry_path)
            .slots()
            .find(|s| s.slot == slot)
            .map(|s| s.device_id.clone()),
    }
}

/// Keep the generation's receivers: once a second follow the hero and respawn
/// whatever died, and on a slow tick follow the fleet registry, so pairing one
/// more drone never interrupts the others. Returns (ending the generation)
/// only when the PRIMARY slot is released.
pub(super) async fn keep_receivers(
    receivers: &mut FleetReceivers<'_>,
    primary_slot: u8,
    progress: &ados_supervisor::sdnotify::MonitorProgress,
) {
    let mut registry_tick = tokio::time::interval(FLEET_RECONCILE_INTERVAL);
    registry_tick.tick().await; // the first tick completes immediately
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let hero_path = std::path::PathBuf::from(crate::fleet_hero::hero_path());
    let registry_path = Path::new(FLEET_REGISTRY_PATH);
    loop {
        tokio::select! {
            _ = registry_tick.tick() => {
                let want = wfb_rx::fleet_slots(&FleetRegistry::load(registry_path))
                    .into_iter()
                    .collect();
                if !receivers.follow_registry(&want, Instant::now()) {
                    return;
                }
            }
            _ = tick.tick() => {
                // The steady-state progress stamp. A healthy generation
                // can hold the select for hours, so without a stamp from
                // inside it the watchdog would conclude the loop had
                // wedged and restart a perfectly good receive plane.
                progress.mark();
                let served = served_drone(primary_slot, &hero_path, registry_path);
                receivers.tick(served, Instant::now()).await;
            }
        }
    }
}
