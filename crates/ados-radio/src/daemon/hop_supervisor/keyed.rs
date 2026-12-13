//! The drone's keyed hopper: while both ends advertise keyed hopping in a
//! fresh RadioCaps, retune to each slot's channel on the slot boundary of this
//! node's slot clock (the clock the ground follows). The coordinated hop
//! stands down while it runs; when the peer stops advertising it the radio
//! returns to the rendezvous channel and the coordinated hop resumes.

use super::*;
use crate::backend::{LivePlanes, RadioBackend};
use crate::hop::caps::{slot_clock_us, CapsExchange, FLAG_KEYED_HOP};
use crate::hop::keyed::KeyedSchedule;

/// How often an idle hopper rechecks whether keyed hopping can start.
const IDLE_RECHECK: Duration = Duration::from_millis(200);

/// Whether the peer's fresh advertisement says it runs keyed hopping.
pub(crate) fn peer_keyed(exchange: &CapsExchange, now: Instant) -> bool {
    exchange
        .peer_fresh(now)
        .is_some_and(|p| p.flags & FLAG_KEYED_HOP != 0)
}

/// What the hopper drives.
#[async_trait]
pub trait KeyedRadio: Send + Sync {
    /// This radio advertises RadioCaps (the userspace backend, up).
    async fn advertises(&self) -> bool;
    /// Fast retune to `channel`; whether it landed.
    async fn retune(&self, channel: u8) -> bool;
}

/// The service's backend under its regulatory posture.
pub struct BackendRadio<'a> {
    pub backend: &'a (dyn RadioBackend<Planes = LivePlanes> + Send + Sync),
    pub region: &'a Posture,
}

#[async_trait]
impl KeyedRadio for BackendRadio<'_> {
    async fn advertises(&self) -> bool {
        self.backend.local_caps().await.is_some()
    }
    async fn retune(&self, channel: u8) -> bool {
        match self.backend.retune(channel, self.region).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(channel, error = %e, "radio.keyed_hop.retune_failed");
                false
            }
        }
    }
}

/// Run the hopper over `schedule` until `cancel`. `home` is where the radio
/// returns when keyed hopping stops.
pub async fn keyed_hopper<R: KeyedRadio + ?Sized>(
    radio: &R,
    schedule: &KeyedSchedule,
    exchange: &CapsExchange,
    home: u8,
    cancel: Shutdown,
) {
    let mut current: Option<u8> = None;
    loop {
        let active = radio.advertises().await && peer_keyed(exchange, Instant::now());
        let wait = if active {
            if !exchange.keyed_active() {
                tracing::info!(slot_ms = schedule.slot_us() / 1_000, channels = ?schedule.channels(), "radio.keyed_hop.start");
                exchange.set_keyed_active(true);
            }
            let target = schedule.channel(schedule.slot_at(slot_clock_us()));
            if current != Some(target) && radio.retune(target).await {
                current = Some(target);
            }
            Duration::from_micros(schedule.until_next_slot(slot_clock_us()))
        } else {
            if exchange.keyed_active() {
                tracing::info!(home, "radio.keyed_hop.stop");
                exchange.set_keyed_active(false);
                radio.retune(home).await;
                current = None;
            }
            IDLE_RECHECK
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = cancel.wait() => {
                exchange.set_keyed_active(false);
                return;
            }
        }
    }
}

/// The keyed schedule for `cfg`; `None` when keyed hopping is not configured,
/// the set has fewer than two channels, or any of them is outside the
/// regulatory-permitted set (`enabled`, empty = unknown, not restricted). The
/// set is never trimmed: the ground walks the configured set, so a trimmed
/// drone set would put the two ends on different orders.
pub fn keyed_schedule(
    cfg: &WfbConfig,
    pair_key: &[u8; 32],
    enabled: &BTreeSet<u8>,
) -> Option<KeyedSchedule> {
    if !cfg.keyed_hop() {
        return None;
    }
    let refused: Vec<u8> = cfg
        .hop_set
        .iter()
        .copied()
        .filter(|c| !enabled.is_empty() && !enabled.contains(c))
        .collect();
    if !refused.is_empty() {
        tracing::warn!(?refused, "radio.keyed_hop.channels_not_permitted");
        return None;
    }
    let s = KeyedSchedule::new(
        crate::hop::keyed::schedule_key(pair_key),
        &cfg.hop_set,
        cfg.hop_slot_ms,
    );
    if s.is_none() {
        tracing::warn!(hop_set = ?cfg.hop_set, "radio.keyed_hop.set_too_small");
    }
    s
}

#[cfg(test)]
#[path = "keyed_tests.rs"]
mod tests;
