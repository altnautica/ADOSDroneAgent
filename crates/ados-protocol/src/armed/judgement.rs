//! Whether an armed aircraft depends on this node right now, one judgement for
//! the armed interlock, the radio applier, unattended plugin updates and the
//! installer.
//!
//! A drone judges its own flight controller. A ground station judges the drones
//! it relays, over the radio or its hotspot, from the snapshot's
//! `relayed_vehicle` block: the vehicle it shows, and the rest of the fleet
//! under `others`. Any one of them armed is enough, since they all fly on its
//! links. It normally has no flight controller of its own (the top-level
//! `armed` of its snapshot is then an empty vehicle's, always false); the
//! interlock also refuses while one plugged into it says it is armed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{vehicle_treated_as_armed, ARMED_STATE_MAX_AGE};
use serde_json::Value;

/// How long a ground station that stops hearing a drone keeps treating it
/// as armed after it last heard it armed. A drone that fades in flight goes on
/// flying; past the hold, or with no armed drone heard, an unheard drone holds
/// no link this node could drop.
pub const LOST_ARMED_HOLD: Duration = Duration::from_secs(60);

/// The ground station's judgement of the drones it relays, each on its own.
/// Heard means a state snapshot younger than [`ARMED_STATE_MAX_AGE`] whose block
/// for that drone is `fresh`. A heard drone is armed unless its relayed state
/// says `armed: false` after a heartbeat; an unheard drone is armed only within
/// [`LOST_ARMED_HOLD`] of the last time it was heard armed, which the quiet block
/// itself also tells (`age_s`), so a reader that has only one snapshot knows it
/// too. A drone that goes quiet, or one heard disarmed, says nothing about any
/// other.
#[derive(Debug, Default)]
struct RelayedArmed {
    /// When each drone was last heard armed, by fleet slot. A drone heard
    /// disarmed has no entry.
    last_armed_at: BTreeMap<Option<u64>, Instant>,
}

impl RelayedArmed {
    fn armed(&mut self, snapshot: Option<(Instant, Value)>, now: Instant) -> bool {
        if let Some((at, state)) = &snapshot {
            let live = now.saturating_duration_since(*at) <= ARMED_STATE_MAX_AGE;
            for block in relayed_blocks(state) {
                let slot = block.get("slot").and_then(Value::as_u64);
                if live && block.get("fresh").and_then(Value::as_bool) == Some(true) {
                    if heard_disarmed(block) {
                        self.last_armed_at.remove(&slot);
                    } else {
                        self.last_armed_at.insert(slot, *at);
                    }
                } else if let Some(quiet_since) = quiet_and_armed_since(*at, block) {
                    let last = self.last_armed_at.entry(slot).or_insert(quiet_since);
                    *last = quiet_since.max(*last);
                }
            }
        }
        self.last_armed_at
            .retain(|_, at| now.saturating_duration_since(*at) < LOST_ARMED_HOLD);
        !self.last_armed_at.is_empty()
    }
}

/// Every relayed drone's block: the shown one, then the others.
fn relayed_blocks(state: &Value) -> impl Iterator<Item = &Value> {
    let shown = state.get("relayed_vehicle");
    let others = shown
        .and_then(|b| b.get("others"))
        .and_then(Value::as_array);
    shown.into_iter().chain(others.into_iter().flatten())
}

/// Whether a drone's state says disarmed, on the word of a heartbeat.
fn heard_disarmed(block: &Value) -> bool {
    let heartbeat = block
        .pointer("/vehicle/last_heartbeat")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    heartbeat && block.pointer("/vehicle/armed").and_then(Value::as_bool) == Some(false)
}

/// When a drone that has gone quiet was last heard, when its last state said
/// armed, off a block read at `at`.
fn quiet_and_armed_since(at: Instant, block: &Value) -> Option<Instant> {
    if block.pointer("/vehicle/armed").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let age = Duration::try_from_secs_f64(block.get("age_s")?.as_f64()?).ok()?;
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
    /// one is judged. On a ground station a flight controller of its own counts
    /// beside the relayed drones while it is connected: the last state of one
    /// that was unplugged says nothing.
    pub fn refuses(&self, ground_station: bool, snapshot: Option<(Instant, Value)>) -> bool {
        let now = Instant::now();
        let live = snapshot
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) <= ARMED_STATE_MAX_AGE);
        let own_armed = snapshot.as_ref().is_some_and(|(_, state)| {
            let is = |key: &str| state.get(key).and_then(Value::as_bool) == Some(true);
            is("fc_connected") && is("armed")
        });
        !live || own_armed || self.link_carries_armed(ground_station, snapshot, now)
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
    fn a_ground_stations_own_armed_flight_controller_refuses() {
        let refuses = |state| VehicleArmed::default().refuses(true, Some((Instant::now(), state)));
        let mut own = gs_state(Some((true, false)));
        assert!(!refuses(own.clone()));
        own["armed"] = json!(true);
        own["fc_connected"] = json!(true);
        assert!(refuses(own.clone()));
        // Unplugged since: its last word no longer holds anything up.
        own["fc_connected"] = json!(false);
        assert!(!refuses(own));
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

    /// A ground station relaying one `(fresh, armed)` drone per entry, the
    /// first one shown; a stale block was last heard `age_s` ago.
    fn fleet_state(drones: &[(bool, bool, u64)]) -> Value {
        let mut blocks: Vec<Value> = drones
            .iter()
            .enumerate()
            .map(|(i, (fresh, armed, age_s))| {
                json!({
                    "slot": i + 1,
                    "system_id": 1,
                    "fresh": fresh,
                    "age_s": *age_s as f64,
                    "vehicle": { "armed": armed, "last_heartbeat": "2026-11-20T00:00:00Z" },
                })
            })
            .collect();
        let mut shown = blocks.remove(0);
        shown["others"] = Value::Array(blocks);
        json!({ "armed": false, "relayed_vehicle": shown })
    }

    #[test]
    fn any_fresh_armed_drone_of_a_fleet_counts() {
        let now = Instant::now();
        let armed = |drones: &[(bool, bool, u64)]| {
            VehicleArmed::default().link_carries_armed(true, Some((now, fleet_state(drones))), now)
        };
        assert!(!armed(&[(true, false, 0), (true, false, 0)]));
        // Whichever one is shown.
        assert!(armed(&[(true, false, 0), (true, true, 0)]));
        assert!(armed(&[(true, true, 0), (true, false, 0)]));
        // One landed long ago and out of range changes nothing about the other.
        assert!(armed(&[(false, false, 300), (true, true, 0)]));
        assert!(!armed(&[(false, true, 300), (true, false, 0)]));
    }

    #[test]
    fn a_disarmed_drone_never_clears_one_that_faded_in_flight() {
        let t0 = Instant::now();
        let v = VehicleArmed::default();
        assert!(v.link_carries_armed(
            true,
            Some((t0, fleet_state(&[(true, false, 0), (true, true, 0)]))),
            t0
        ));
        // Drone 2 fades while drone 1 is still heard, disarmed.
        let later = t0 + Duration::from_secs(20);
        let faded = fleet_state(&[(true, false, 0), (false, true, 20)]);
        assert!(v.link_carries_armed(true, Some((later, faded)), later));
        // Heard again, disarmed: only its own word clears it.
        let landed = fleet_state(&[(false, false, 5), (true, false, 0)]);
        assert!(!v.link_carries_armed(true, Some((later, landed)), later));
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
