//! The ground's keyed hopper: once the drone and this station both advertise
//! keyed hopping and hear each other, retune the receive group to each slot's
//! channel on the slot boundary of the drone's slot clock, read through the
//! RadioCaps clock offset. The drone sends no hop announce while it runs. When
//! the drone goes quiet or stops hearing this station the group returns to the
//! rendezvous channel, where the drone's presence beacon finds it.

use ados_link_model::hop::caps::slot_clock_us_at;
use ados_link_model::hop::keyed::{schedule_key, KeyedPhase, KeyedSchedule, KeyedStart};

use super::*;
use crate::wfb_rx::{GroundRadio, RadioGroup};

/// How often an idle hopper rechecks whether keyed hopping can start.
const IDLE_RECHECK: Duration = Duration::from_millis(200);

/// Run for the service's lifetime over the hop set and slot, advertising keyed
/// hopping from the first schedule on. Exits at once, never advertising it,
/// when the set lacks the rendezvous channel `home` (both ends start from it
/// and fall back to it) or has under two channels.
pub async fn keyed_follow_loop(
    cache: GsPresenceCache,
    radio: Arc<dyn GroundRadio>,
    setter: Arc<dyn ChannelSetter>,
    group: RadioGroup,
    hop_set: Vec<u8>,
    slot_ms: u16,
    home: u8,
) {
    if !hop_set.contains(&home) {
        tracing::warn!(home, ?hop_set, "ground_keyed_hop_home_not_in_set");
        return;
    }
    let exchange = cache.caps();
    let mut schedule: Option<(KeyedSchedule, [u8; 32])> = None;
    let mut start = KeyedStart::default();
    let mut current: Option<u8> = None;
    loop {
        // The schedule follows the pair key: a re-pair re-keys the order.
        if let Some(k) = resolve_pair_key().0 {
            if schedule.as_ref().is_none_or(|(_, held)| *held != k) {
                schedule = KeyedSchedule::new(schedule_key(&k), &hop_set, slot_ms).map(|s| (s, k));
                if schedule.is_none() {
                    tracing::warn!(?hop_set, "ground_keyed_hop_set_too_small");
                    return;
                }
                exchange.enable_keyed();
            }
        }
        let iface = group.lock().await.first().cloned();
        let now = std::time::Instant::now();
        let offset = exchange.peer_clock_offset_us(now).unwrap_or(0);
        let drone_clock =
            |at: std::time::Instant| (slot_clock_us_at(at) as i64 + offset).max(0) as u64;
        let hop = match (&schedule, radio.local_caps(), &iface) {
            (Some((s, _)), Some(_), Some(iface)) => {
                let ready = exchange.keyed_ready_at(now);
                Some((s, iface, start.step(s, now, drone_clock(now), ready)))
            }
            _ => None,
        };
        let wait = if let Some((s, iface, KeyedPhase::Hop)) = hop {
            if !exchange.keyed_active() {
                tracing::info!(slot_ms = s.slot_us() / 1_000, channels = ?s.channels(), "ground_keyed_hop_start");
                exchange.set_keyed_active(true);
            }
            let slot = s.slot_at(drone_clock(now));
            let target = s.channel(slot);
            if current != Some(target) {
                if setter.set_channel(iface, target).await {
                    current = Some(target);
                } else {
                    tracing::warn!(channel = target, "ground_keyed_hop_retune_failed");
                }
            }
            s.until_end(slot, drone_clock(std::time::Instant::now()))
        } else {
            if exchange.keyed_active() {
                tracing::info!(home, "ground_keyed_hop_stop");
                exchange.set_keyed_active(false);
                if let Some(iface) = &iface {
                    setter.set_channel(iface, home).await;
                }
                current = None;
            }
            match hop {
                Some((_, _, KeyedPhase::Home(Some(left)))) => {
                    left.saturating_sub(now.elapsed()).min(IDLE_RECHECK)
                }
                _ => IDLE_RECHECK,
            }
        };
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
#[path = "keyed_tests.rs"]
mod tests;
