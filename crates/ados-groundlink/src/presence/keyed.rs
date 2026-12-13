//! The ground's keyed hopper: while the drone and this station both advertise
//! keyed hopping, retune the receive group to each slot's channel on the slot
//! boundary of the drone's slot clock, read through the RadioCaps clock offset.
//! The drone sends no hop announce while it runs. When the drone's
//! advertisement ages out the group returns to the rendezvous channel, where
//! the drone's presence beacon finds it.

use ados_radio::hop::caps::{slot_clock_us, FLAG_KEYED_HOP};
use ados_radio::hop::keyed::{schedule_key, KeyedSchedule};

use super::*;
use crate::wfb_rx::{GroundRadio, RadioGroup};

/// How often an idle hopper rechecks whether keyed hopping can start.
const IDLE_RECHECK: Duration = Duration::from_millis(200);

/// Run for the service's lifetime over `cfg`'s hop set and slot. Exits at once
/// when keyed hopping is not configured or the set has under two channels.
pub async fn keyed_follow_loop(
    cache: GsPresenceCache,
    radio: Arc<dyn GroundRadio>,
    setter: Arc<dyn ChannelSetter>,
    group: RadioGroup,
    hop_set: Vec<u8>,
    slot_ms: u16,
    home: u8,
) {
    let mut schedule: Option<(KeyedSchedule, [u8; 32])> = None;
    let mut current: Option<u8> = None;
    loop {
        let now = std::time::Instant::now();
        let exchange = cache.caps();
        let offset = exchange
            .peer_fresh(now)
            .filter(|p| p.flags & FLAG_KEYED_HOP != 0)
            .and(exchange.peer_clock_offset_us(now));
        let key = resolve_pair_key().0;
        // The schedule follows the pair key: a re-pair re-keys the order.
        if let Some(k) = key {
            if schedule.as_ref().is_none_or(|(_, held)| *held != k) {
                schedule = KeyedSchedule::new(schedule_key(&k), &hop_set, slot_ms).map(|s| (s, k));
                if schedule.is_none() {
                    tracing::warn!(?hop_set, "ground_keyed_hop_set_too_small");
                    return;
                }
            }
        }
        let iface = group.lock().await.first().cloned();
        let wait = match (&schedule, offset, radio.local_caps(), iface) {
            (Some((s, _)), Some(offset), Some(_), Some(iface)) => {
                if !exchange.keyed_active() {
                    tracing::info!(slot_ms = s.slot_us() / 1_000, channels = ?s.channels(), "ground_keyed_hop_start");
                    exchange.set_keyed_active(true);
                }
                let drone_clock = (slot_clock_us() as i64 + offset).max(0) as u64;
                let target = s.channel(s.slot_at(drone_clock));
                if current != Some(target) {
                    if setter.set_channel(&iface, target).await {
                        current = Some(target);
                    } else {
                        tracing::warn!(channel = target, "ground_keyed_hop_retune_failed");
                    }
                }
                let drone_clock = (slot_clock_us() as i64 + offset).max(0) as u64;
                Duration::from_micros(s.until_next_slot(drone_clock))
            }
            (_, _, _, iface) => {
                if exchange.keyed_active() {
                    tracing::info!(home, "ground_keyed_hop_stop");
                    exchange.set_keyed_active(false);
                    if let Some(iface) = iface {
                        setter.set_channel(&iface, home).await;
                    }
                    current = None;
                }
                IDLE_RECHECK
            }
        };
        tokio::time::sleep(wait).await;
    }
}
