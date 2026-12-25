//! What the mirror publishes: the `mission` block of the state snapshot and
//! the mirror file.

use std::time::{Duration, Instant};

use ados_swarm::geo::GeoOrigin;
use serde_json::{json, Value};

use super::download::Download;
use super::status::{MissionStatus, Vehicle};
use super::wire::ItemInt;
use super::MirrorCore;
use crate::state::VehicleState;

/// The mission commands whose `x`/`y`/`z` are a place to fly to.
const POSITIONED_COMMANDS: [u16; 8] = [16, 17, 18, 19, 21, 22, 31, 82];
/// How long the vehicle's own position counts as current for the target:
/// five samples of the 5 Hz GLOBAL_POSITION_INT stream.
const POSITION_FRESH: Duration = Duration::from_secs(1);

/// The vehicle's own position, sampled from the state aggregator.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VehiclePosition {
    /// The last GLOBAL_POSITION_INT.
    pub global: Option<GlobalFix>,
    /// The last LOCAL_POSITION_NED `[n, e, d]`, metres, and when it was decoded.
    pub local: Option<([f64; 3], Instant)>,
}

/// One GLOBAL_POSITION_INT and when it was decoded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlobalFix {
    pub lat_deg: f64,
    pub lon_deg: f64,
    pub alt_msl_m: f64,
    /// Above home.
    pub alt_rel_m: f64,
    pub at: Instant,
}

impl VehiclePosition {
    pub fn of(s: &VehicleState) -> Self {
        Self {
            global: s.position_at.map(|at| GlobalFix {
                lat_deg: s.lat,
                lon_deg: s.lon,
                alt_msl_m: s.alt_msl,
                alt_rel_m: s.alt_rel,
                at,
            }),
            local: s
                .local_ned
                .zip(s.local_at)
                .map(|([n, e, d, ..], at)| ([n, e, d], at)),
        }
    }
}

impl MirrorCore {
    /// The mission status now.
    pub fn status(&mut self, now: Instant) -> MissionStatus {
        let v = Vehicle {
            armed: self.armed,
            custom_mode: self.custom_mode,
            table: self.table(),
        };
        let items = self.mirror.present.then_some(self.mirror.items.len());
        self.tracker.compute(v, items, now)
    }

    /// The `mission` block of the state snapshot: the mission state, the
    /// mirror's `rev`, `uploads_seen`, and the `target` at the current `seq`.
    /// The items are not in it: a reader loads them from the mirror file
    /// (the `mission-mirror` sidecar) when `rev` changes, so a long mission does not
    /// ride every snapshot. `route_stale` is set while the mirror may not hold
    /// the FC's plan ([`Self::mirror_stale`]).
    pub fn state_json(&mut self, now: Instant) -> Value {
        let status = self.status(now);
        let mut v = status.to_json();
        if let Value::Object(map) = &mut v {
            map.insert("rev".into(), json!(self.mirror.rev));
            if self.mirror_stale() {
                map.insert("route_stale".into(), json!(true));
            }
            map.insert("uploads_seen".into(), json!(self.tracker.uploads_seen()));
            if let Some(target) = self.target_json(status.seq, now) {
                map.insert("target".into(), target);
            }
        }
        v
    }

    /// The mirror may not hold the plan the FC flies: none yet, a download
    /// wanted or under way (a failed one backs off still wanting it), or
    /// MISSION_CURRENT's `total` disagrees with it.
    fn mirror_stale(&self) -> bool {
        if !self.mirror.present || self.want_download || !matches!(self.download, Download::Idle) {
            return true;
        }
        self.last_total.is_some_and(|t| self.disagrees_with(t))
    }

    /// The mirror is absent, or its item count is not the FC's `total` (plus
    /// ArduPilot's home slot; an empty plan may still hold the home slot).
    pub(super) fn disagrees_with(&self, total: u16) -> bool {
        let expect = usize::from(total) + usize::from(self.table().home_slot());
        let have = self.mirror.items.len();
        !self.mirror.present || (have != expect && !(total == 0 && have <= 1))
    }

    /// The mirrored item at MISSION_CURRENT `seq` (`seq`, `cmd`, `ned`,
    /// `radius_m`), `None` when the mirror holds none there. ArduPilot's home
    /// slot is not a flown item.
    fn target_json(&self, seq: Option<u16>, now: Instant) -> Option<Value> {
        let seq = seq.filter(|s| !(self.table().home_slot() && *s == 0))?;
        let item = self
            .mirror
            .items
            .get(usize::from(seq))
            .filter(|i| i.seq == seq)?;
        let mut target = json!({
            "seq": seq, "cmd": item.command, "ned": self.item_ned(item, now),
        });
        // LOITER_TURNS and LOITER_TO_ALT carry the radius in param3, signed
        // for the direction; Copter's LOITER_TIME has none.
        let radius = f64::from(item.param3.abs());
        if matches!(item.command, 18 | 31) && radius > 0.0 {
            target["radius_m"] = json!(radius);
        }
        Some(target)
    }

    /// The item's position in the FC's local NED frame (the frame of
    /// LOCAL_POSITION_NED), placed by its offset from the vehicle's own fresh
    /// fix. `None` for an item without a position, a zero position (here), a
    /// terrain or non-global frame, or without a fresh position of both kinds.
    fn item_ned(&self, item: &ItemInt, now: Instant) -> Option<[f64; 3]> {
        if !POSITIONED_COMMANDS.contains(&item.command) || (item.x == 0 && item.y == 0) {
            return None;
        }
        let fresh = |at: Instant| now.saturating_duration_since(at) < POSITION_FRESH;
        let g = self
            .position
            .global
            .filter(|g| fresh(g.at) && (g.lat_deg != 0.0 || g.lon_deg != 0.0))?;
        let (local, _) = self.position.local.filter(|(_, at)| fresh(*at))?;
        let vehicle_alt = match item.frame {
            // MAV_FRAME_GLOBAL(_INT): AMSL.
            0 | 5 => g.alt_msl_m,
            // MAV_FRAME_GLOBAL_RELATIVE_ALT(_INT): above home.
            3 | 6 => g.alt_rel_m,
            _ => return None,
        };
        let off = GeoOrigin::new(g.lat_deg, g.lon_deg, vehicle_alt).to_ned(
            f64::from(item.x) / 1e7,
            f64::from(item.y) / 1e7,
            f64::from(item.z),
        );
        Some([local[0] + off.n, local[1] + off.e, local[2] + off.d])
    }

    /// The mirror file body (the `mission-mirror` sidecar): the full mirror in
    /// MISSION_ITEM_INT field order. `GET /api/v1/mission` serves it with the
    /// live mission state added.
    pub fn mirror_json(&self) -> Value {
        json!({
            "rev": self.mirror.rev,
            "present": self.mirror.present,
            "count": self.mirror.items.len(),
            "home_slot": self.mirror.home_slot,
            "items": self.mirror.items.iter().map(|i| json!({
                "param1": i.param1, "param2": i.param2, "param3": i.param3, "param4": i.param4,
                "x": i.x, "y": i.y, "z": i.z, "seq": i.seq, "command": i.command,
                "frame": i.frame, "current": i.current, "autocontinue": i.autocontinue,
                "mission_type": 0,
            })).collect::<Vec<_>>(),
        })
    }
}
