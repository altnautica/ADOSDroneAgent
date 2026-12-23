//! Whether an armed aircraft depends on this node right now, one judgement for
//! the armed interlock, the radio applier, unattended plugin updates and the
//! installer.
//!
//! A drone judges its own flight controller. A ground station has none (the
//! top-level `armed` of its state snapshot is its own empty vehicle, always
//! false), so it judges the drone it relays, from the snapshot's
//! `relayed_vehicle` block.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{vehicle_treated_as_armed, ARMED_STATE_MAX_AGE};
use serde_json::Value;

/// How long a ground station that stops hearing its drone keeps treating it
/// as armed after it last heard it armed. A drone that fades in flight goes on
/// flying; past the hold, or with no armed drone heard, an unheard drone holds
/// no link this node could drop.
pub const LOST_ARMED_HOLD: Duration = Duration::from_secs(60);

/// The ground station's judgement of the drone it relays. Heard means a state
/// snapshot younger than [`ARMED_STATE_MAX_AGE`] whose `relayed_vehicle` block
/// is `fresh`. A heard drone is armed unless its relayed state says `armed:
/// false` after a heartbeat; an unheard drone is armed only within
/// [`LOST_ARMED_HOLD`] of the last time it was heard armed, which the quiet block
/// itself also tells (`age_s`), so a reader that has only one snapshot knows it too.
#[derive(Debug, Default)]
struct RelayedArmed {
    last_armed_at: Option<Instant>,
}

impl RelayedArmed {
    fn armed(&mut self, snapshot: Option<(Instant, Value)>, now: Instant) -> bool {
        let quiet_since = snapshot.as_ref().and_then(quiet_and_armed_since);
        let heard = snapshot
            .filter(|(at, _)| now.saturating_duration_since(*at) <= ARMED_STATE_MAX_AGE)
            .and_then(|(at, state)| {
                let relayed = state.get("relayed_vehicle")?;
                if relayed.get("fresh").and_then(Value::as_bool) != Some(true) {
                    return None;
                }
                let vehicle = relayed.get("vehicle");
                let heartbeat = vehicle
                    .and_then(|v| v.get("last_heartbeat"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                let disarmed = heartbeat
                    && vehicle
                        .and_then(|v| v.get("armed"))
                        .and_then(Value::as_bool)
                        == Some(false);
                Some((at, !disarmed))
            });
        match heard {
            Some((at, armed)) => {
                self.last_armed_at = armed.then_some(at);
                armed
            }
            None => {
                self.last_armed_at = self.last_armed_at.max(quiet_since);
                self.last_armed_at
                    .is_some_and(|at| now.saturating_duration_since(at) < LOST_ARMED_HOLD)
            }
        }
    }
}

/// When a drone that has gone quiet was last heard, when its last state said armed.
fn quiet_and_armed_since((at, state): &(Instant, Value)) -> Option<Instant> {
    let relayed = state.get("relayed_vehicle")?;
    if relayed.pointer("/vehicle/armed").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let age = Duration::try_from_secs_f64(relayed.get("age_s")?.as_f64()?).ok()?;
    at.checked_sub(age)
}

/// The shared judgement. Clones share what was last heard, so the interlock and
/// the radio applier never disagree about the same drone.
#[derive(Debug, Clone, Default)]
pub struct VehicleArmed {
    relayed: Arc<Mutex<RelayedArmed>>,
}

impl VehicleArmed {
    /// Whether an armed aircraft rides this node's own radio link. On a ground
    /// station that hears no drone (nor heard one armed lately), and equally
    /// one with no state at all, restarting the radio drops nothing: false.
    pub fn link_carries_armed(
        &self,
        ground_station: bool,
        snapshot: Option<(Instant, Value)>,
        now: Instant,
    ) -> bool {
        if ground_station {
            let mut relayed = self.relayed.lock().unwrap_or_else(|p| p.into_inner());
            relayed.armed(snapshot, now)
        } else {
            vehicle_treated_as_armed(snapshot)
        }
    }

    /// Whether the interlock refuses. A missing or stale snapshot proves
    /// nothing about any vehicle, so it refuses on either profile; only a live
    /// one is judged.
    pub fn refuses(&self, ground_station: bool, snapshot: Option<(Instant, Value)>) -> bool {
        let now = Instant::now();
        let live = snapshot
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) <= ARMED_STATE_MAX_AGE);
        !live || self.link_carries_armed(ground_station, snapshot, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A ground station's state snapshot: its own (absent) FC disarmed at the
    /// top level, and the relayed drone as the router stamps it.
    fn gs_state(relayed: Option<(bool, bool)>) -> Value {
        let mut s = json!({ "armed": false, "mavlink_alive": false });
        if let Some((fresh, armed)) = relayed {
            s["relayed_vehicle"] = json!({
                "source": "relayed",
                "fresh": fresh,
                "vehicle": { "armed": armed, "last_heartbeat": "2026-11-20T00:00:00Z" },
            });
        }
        s
    }

    #[test]
    fn a_ground_station_judges_the_drone_it_relays_not_its_own_empty_fc() {
        let t0 = Instant::now();
        let v = VehicleArmed::default();
        // Hearing an armed drone: armed, though the top-level `armed` is false.
        assert!(v.link_carries_armed(true, Some((t0, gs_state(Some((true, true))))), t0));
        assert!(!v.link_carries_armed(true, Some((t0, gs_state(Some((true, false))))), t0));
        // A heard drone whose arm state was never read (no heartbeat) is armed.
        let mut no_hb = gs_state(Some((true, false)));
        no_hb["relayed_vehicle"]["vehicle"]["last_heartbeat"] = json!("");
        assert!(v.link_carries_armed(true, Some((t0, no_hb)), t0));
        // A drone reads its own FC's `armed`, and missing state as armed.
        let v = VehicleArmed::default();
        assert!(!v.link_carries_armed(false, Some((t0, gs_state(Some((true, true))))), t0));
        assert!(v.link_carries_armed(false, None, t0));
    }

    #[test]
    fn a_ground_station_that_hears_no_drone_is_free_unless_it_last_heard_one_armed() {
        let t0 = Instant::now();
        // Never heard a drone, a stale relayed block, or no state at all.
        let v = VehicleArmed::default();
        assert!(!v.link_carries_armed(true, Some((t0, gs_state(None))), t0));
        assert!(!v.link_carries_armed(true, Some((t0, gs_state(Some((false, true))))), t0));
        assert!(!v.link_carries_armed(true, None, t0));
        // Last heard disarmed, then gone.
        let v = VehicleArmed::default();
        assert!(!v.link_carries_armed(true, Some((t0, gs_state(Some((true, false))))), t0));
        let later = t0 + Duration::from_secs(5);
        assert!(!v.link_carries_armed(true, Some((later, gs_state(None))), later));
        // A fade in flight: last heard armed holds for the hold.
        let v = VehicleArmed::default();
        assert!(v.link_carries_armed(true, Some((t0, gs_state(Some((true, true))))), t0));
        let quiet = t0 + LOST_ARMED_HOLD - Duration::from_secs(1);
        assert!(v.link_carries_armed(true, Some((quiet, gs_state(Some((false, true))))), quiet));
        assert!(v.link_carries_armed(true, None, quiet));
        let past = t0 + LOST_ARMED_HOLD;
        assert!(!v.link_carries_armed(true, Some((past, gs_state(Some((false, true))))), past));
    }

    #[test]
    fn one_snapshot_tells_a_first_time_reader_how_long_an_armed_drone_is_quiet() {
        let now = Instant::now();
        let quiet = |armed: bool, age_s: u64| {
            let mut s = gs_state(Some((false, armed)));
            s["relayed_vehicle"]["age_s"] = json!(age_s as f64);
            Some((now, s))
        };
        let armed = |snap| VehicleArmed::default().link_carries_armed(true, snap, now);
        assert!(armed(quiet(true, 10)));
        assert!(!armed(quiet(false, 10)));
        assert!(!armed(quiet(true, LOST_ARMED_HOLD.as_secs())));
    }
}
