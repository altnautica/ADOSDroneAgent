//! The drone's keyed hopper: once both ends advertise keyed hopping and hear
//! each other, retune to each slot's channel on the slot boundary of this
//! node's slot clock (the clock the ground follows). The coordinated hop
//! stands down while it runs; when the peer goes quiet or stops hearing this
//! end the radio returns to the rendezvous channel and the coordinated hop
//! resumes.

use super::*;
use crate::backend::{LivePlanes, RadioBackend};
use ados_link_model::hop::caps::{slot_clock_us, slot_clock_us_at, CapsExchange};
use ados_link_model::hop::keyed::{KeyedPhase, KeyedSchedule, KeyedStart};

/// How often an idle hopper rechecks whether keyed hopping can start.
const IDLE_RECHECK: Duration = Duration::from_millis(200);
/// How long one answer to [`KeyedRadio::advertises`] is used: it asks the
/// radio driver, too slow for every slot.
const ADVERTISES_RECHECK: Duration = Duration::from_secs(1);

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

/// Run the hopper over `schedule` until `cancel`, advertising keyed hopping
/// through `exchange`. `home` is where the radio returns when keyed hopping
/// stops.
pub async fn keyed_hopper<R: KeyedRadio + ?Sized>(
    radio: &R,
    schedule: &KeyedSchedule,
    exchange: &CapsExchange,
    home: u8,
    cancel: Shutdown,
) {
    exchange.enable_keyed();
    let mut start = KeyedStart::default();
    let mut current: Option<u8> = None;
    let mut advertises = radio.advertises().await;
    let mut asked = Instant::now();
    loop {
        let now = Instant::now();
        let clock = slot_clock_us_at(now);
        let slot = schedule.slot_at(clock);
        let ready = exchange.keyed_ready_at(now).filter(|_| advertises);
        let phase = start.step(schedule, now, clock, ready);
        if phase == KeyedPhase::Hop {
            if !exchange.keyed_active() {
                tracing::info!(slot_ms = schedule.slot_us() / 1_000, channels = ?schedule.channels(), "radio.keyed_hop.start");
                exchange.set_keyed_active(true);
            }
            let target = schedule.channel(slot);
            if current != Some(target) && radio.retune(target).await {
                current = Some(target);
            }
        } else if exchange.keyed_active() {
            tracing::info!(home, "radio.keyed_hop.stop");
            exchange.set_keyed_active(false);
            radio.retune(home).await;
            current = None;
        }
        // After the retune, so asking never delays a hop.
        if asked.elapsed() >= ADVERTISES_RECHECK {
            advertises = radio.advertises().await;
            asked = Instant::now();
        }
        let wait = match phase {
            KeyedPhase::Hop => schedule.until_end(slot, slot_clock_us()),
            KeyedPhase::Home(None) => IDLE_RECHECK,
            KeyedPhase::Home(Some(left)) => left.saturating_sub(now.elapsed()).min(IDLE_RECHECK),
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
/// the set lacks the rendezvous channel (both ends start from it and fall back
/// to it), has fewer than two channels, or lists one outside the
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
    let home = cfg.rendezvous_channel();
    if !cfg.hop_set.contains(&home) {
        tracing::warn!(home, hop_set = ?cfg.hop_set, "radio.keyed_hop.home_not_in_set");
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
        ados_link_model::hop::keyed::schedule_key(pair_key),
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
