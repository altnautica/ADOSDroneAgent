//! The mission's navigation items, loaded from the router's mirror file and
//! placed in the flight controller's local NED frame.

use std::path::Path;

use ados_protocol::geo::{e7_to_deg, LocalTangent};
use serde::Deserialize;
use serde_json::{json, Value};

/// The file the router rewrites beside its state socket on every change of
/// the mirrored mission, before it publishes the new `rev`.
pub const MIRROR_FILE: &str = "mission-mirror.json";
/// The mission commands whose `x`/`y`/`z` are a place to fly to.
const NAV_COMMANDS: [u16; 8] = [16, 17, 18, 19, 21, 22, 31, 82];
/// MAV_CMD_DO_CHANGE_SPEED.
const CMD_DO_CHANGE_SPEED: u16 = 178;
/// MAV_CMD_DO_LAND_START.
const CMD_DO_LAND_START: u16 = 189;
/// The most navigation items the route carries.
const ROUTE_CAP: usize = 256;
/// How long the vehicle's own position counts as current, milliseconds: five
/// samples of the 5 Hz GLOBAL_POSITION_INT stream.
const POSITION_FRESH_MS: u64 = 1000;

/// The parts of the mirror file the route needs. A MAVLink parameter can be
/// NaN, which the file writes as `null`.
#[derive(Debug, Deserialize)]
struct MirrorFile {
    rev: u64,
    home_slot: bool,
    items: Vec<MirrorItem>,
}

#[derive(Debug, Deserialize)]
struct MirrorItem {
    seq: u32,
    command: u16,
    frame: u8,
    x: i32,
    y: i32,
    z: Option<f64>,
    param1: Option<f64>,
    param2: Option<f64>,
}

/// The route of one mirror revision.
#[derive(Debug)]
pub struct Route {
    rev: u64,
    items: Vec<MirrorItem>,
    /// The mission has more navigation items than [`ROUTE_CAP`].
    truncated: bool,
    /// The horizontal DO_CHANGE_SPEED items (`seq`, `mps`).
    speeds: Vec<Value>,
    /// The mission has a landing sequence (DO_LAND_START).
    land_start: bool,
}

impl Route {
    /// The route in a mirror file's text; `None` when it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let file: MirrorFile = serde_json::from_str(text).ok()?;
        let flown = || {
            file.items
                .iter()
                .filter(|i| !(file.home_slot && i.seq == 0))
        };
        // Speed type 0 (air) or 1 (ground) is the horizontal speed on a
        // copter; -1 or 0 changes nothing.
        let speeds = flown()
            .filter(|i| i.command == CMD_DO_CHANGE_SPEED && i.param1.is_some_and(|t| t < 1.5))
            .filter_map(|i| {
                let mps = i.param2.filter(|v| *v > 0.0)?;
                Some(json!({"seq": i.seq, "mps": mps}))
            })
            .collect();
        let truncated = flown()
            .filter(|i| NAV_COMMANDS.contains(&i.command))
            .nth(ROUTE_CAP)
            .is_some();
        let land_start = flown().any(|i| i.command == CMD_DO_LAND_START);
        let (rev, home_slot) = (file.rev, file.home_slot);
        let items = file
            .items
            .into_iter()
            .filter(|i| !(home_slot && i.seq == 0) && NAV_COMMANDS.contains(&i.command))
            .take(ROUTE_CAP)
            .collect();
        Some(Self {
            rev,
            items,
            truncated,
            speeds,
            land_start,
        })
    }

    /// Load the route of revision `rev` from the mirror file at `path`;
    /// `None` when the file is missing, unreadable or of another revision.
    pub async fn load(path: &Path, rev: u64) -> Option<Self> {
        let text = match tokio::fs::read_to_string(path).await {
            Ok(text) => text,
            Err(e) => {
                tracing::debug!(error = %e, "pilot_mission_mirror_unreadable");
                return None;
            }
        };
        Self::parse(&text).filter(|r| r.rev == rev)
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Write the route into the feed payload `mission`, each item placed by
    /// its offset from the vehicle's own fix in `snapshot`.
    pub fn fill(&self, mission: &mut serde_json::Map<String, Value>, here: Option<Here>) {
        let route = self
            .items
            .iter()
            .map(|i| {
                // The item's height above home where its frame gives one
                // (MAV_FRAME_GLOBAL_RELATIVE_ALT(_INT)).
                let up_m = i.z.filter(|_| matches!(i.frame, 3 | 6));
                json!({
                    "seq": i.seq,
                    "cmd": i.command,
                    "ned": here.as_ref().and_then(|h| h.place(i)),
                    "here": i.x == 0 && i.y == 0,
                    "up_m": up_m,
                })
            })
            .collect();
        mission.insert("route".into(), Value::Array(route));
        mission.insert("speeds".into(), Value::Array(self.speeds.clone()));
        mission.insert("land_start".into(), json!(self.land_start));
        if self.truncated {
            mission.insert("items_truncated".into(), json!(true));
        }
    }
}

/// Where the vehicle is, in both frames, from one state snapshot.
#[derive(Debug, Clone, Copy)]
pub struct Here {
    /// Tangent to the earth at the vehicle, at its AMSL altitude.
    amsl: LocalTangent,
    /// The same, at its altitude above home.
    above_home: LocalTangent,
    local: [f64; 3],
}

impl Here {
    /// `None` without a fresh position in both frames, which places nothing.
    pub fn of(snapshot: &Value) -> Option<Self> {
        let fresh = |age: Option<&Value>| {
            age.and_then(Value::as_u64)
                .is_some_and(|a| a < POSITION_FRESH_MS)
        };
        let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite());
        let global = snapshot
            .get("position")
            .filter(|_| fresh(snapshot.get("position_age_ms")))?;
        let local = snapshot
            .get("local_position")
            .filter(|l| fresh(l.get("age_ms")))?;
        let (lat, lon) = (num(global, "lat")?, num(global, "lon")?);
        if lat == 0.0 && lon == 0.0 {
            return None;
        }
        Some(Self {
            amsl: LocalTangent::new(lat, lon, num(global, "alt_msl")?),
            above_home: LocalTangent::new(lat, lon, num(global, "alt_rel")?),
            local: [num(local, "x")?, num(local, "y")?, num(local, "z")?],
        })
    }

    /// The item's position in the frame of LOCAL_POSITION_NED. `None` for a
    /// zero position (here) and a terrain or non-global frame.
    fn place(&self, item: &MirrorItem) -> Option<[f64; 3]> {
        if item.x == 0 && item.y == 0 {
            return None;
        }
        let origin = match item.frame {
            // MAV_FRAME_GLOBAL(_INT): AMSL.
            0 | 5 => &self.amsl,
            // MAV_FRAME_GLOBAL_RELATIVE_ALT(_INT): above home.
            3 | 6 => &self.above_home,
            _ => return None,
        };
        let [n, e, d] = origin.to_ned(e7_to_deg(item.x), e7_to_deg(item.y), item.z?);
        Some([self.local[0] + n, self.local[1] + e, self.local[2] + d])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(seq: u32, command: u16, frame: u8, lat: f64, lon: f64, z: f64) -> Value {
        json!({"param1": 1.0, "param2": 3.0, "param3": 0.0, "param4": null,
               "x": (lat * 1e7).round(), "y": (lon * 1e7).round(), "z": z, "seq": seq,
               "command": command, "frame": frame, "current": 0, "autocontinue": 1,
               "mission_type": 0})
    }

    fn file(items: Vec<Value>) -> String {
        // The router writes `x` and `y` as integers.
        let mut items = items;
        for i in &mut items {
            for k in ["x", "y"] {
                i[k] = json!(i[k].as_f64().unwrap() as i64);
            }
        }
        json!({"rev": 7, "present": true, "count": items.len(), "home_slot": true,
               "items": items})
        .to_string()
    }

    fn snapshot() -> Value {
        json!({"position": {"lat": 47.0, "lon": 8.5, "alt_msl": 500.0, "alt_rel": 3.0},
               "position_age_ms": 100,
               "local_position": {"x": 5.0, "y": 5.0, "z": -3.0, "age_ms": 80}})
    }

    fn filled(route: &Route, snap: &Value) -> Value {
        let mut m = serde_json::Map::new();
        route.fill(&mut m, Here::of(snap));
        Value::Object(m)
    }

    #[test]
    fn items_are_placed_from_the_vehicles_own_fix() {
        let north = 47.0 + 20.0 * ados_protocol::geo::M_TO_DEG;
        let route = Route::parse(&file(vec![
            item(0, 16, 0, 47.0, 8.5, 497.0),
            item(1, 16, 6, north, 8.5, 10.0),
            item(2, 16, 5, north, 8.5, 510.0),
            item(3, 19, 6, 0.0, 0.0, 12.0),
            item(4, 16, 11, north, 8.5, 10.0),
            item(5, 93, 6, north, 8.5, 10.0),
        ]))
        .unwrap();
        let m = filled(&route, &snapshot());
        let r = m["route"].as_array().unwrap();
        // The home slot and the item without a place are not on the route.
        let seqs: Vec<u64> = r.iter().map(|i| i["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, [1, 2, 3, 4]);
        let ned = |i: usize| -> Vec<f64> {
            let a = r[i]["ned"].as_array().unwrap();
            a.iter().map(|v| v.as_f64().unwrap()).collect()
        };
        for (got, want) in [(ned(0), [25.0, 5.0, -10.0]), (ned(1), [25.0, 5.0, -13.0])] {
            for (g, w) in got.iter().zip(want) {
                assert!((g - w).abs() < 0.05, "{got:?} {want:?}");
            }
        }
        assert_eq!((&r[0]["up_m"], &r[1]["up_m"]), (&json!(10.0), &Value::Null));
        // Latitude and longitude 0 is "here"; a terrain frame is not placed.
        assert!(r[2]["ned"].is_null() && r[2]["here"] == true);
        assert!(r[3]["ned"].is_null() && r[3]["here"] == false);
    }

    #[test]
    fn a_landing_sequence_is_named_whether_or_not_it_has_a_place() {
        for start in [
            item(2, 189, 6, 47.0, 8.5, 0.0),
            item(2, 189, 2, 0.0, 0.0, 0.0),
        ] {
            let with = Route::parse(&file(vec![item(1, 16, 6, 47.0, 8.5, 10.0), start])).unwrap();
            assert_eq!(filled(&with, &snapshot())["land_start"], json!(true));
        }
        let without = Route::parse(&file(vec![item(1, 21, 6, 47.0, 8.5, 0.0)])).unwrap();
        assert_eq!(filled(&without, &snapshot())["land_start"], json!(false));
    }

    #[test]
    fn a_stale_vehicle_position_places_nothing() {
        let route = Route::parse(&file(vec![item(1, 16, 6, 47.001, 8.5, 10.0)])).unwrap();
        for (k, stale) in [
            ("position_age_ms", json!(1500)),
            ("position_age_ms", Value::Null),
            ("local_position", Value::Null),
        ] {
            let mut snap = snapshot();
            snap[k] = stale;
            assert!(filled(&route, &snap)["route"][0]["ned"].is_null(), "{k}");
        }
    }

    #[test]
    fn horizontal_speed_items_and_truncation_are_reported() {
        let route = Route::parse(&file(vec![
            item(1, 16, 6, 47.001, 8.5, 10.0),
            item(2, 178, 2, 0.0, 0.0, 0.0),
            item(3, 31, 6, 47.001, 8.5, 10.0),
        ]))
        .unwrap();
        let m = filled(&route, &snapshot());
        assert_eq!(m["speeds"], json!([{"seq": 2, "mps": 3.0}]));
        assert_eq!(m["route"].as_array().unwrap().len(), 2);
        assert!(m.get("items_truncated").is_none());
        // A climb-rate change (type 2) is not a horizontal speed.
        let mut climb = item(1, 178, 2, 0.0, 0.0, 0.0);
        climb["param1"] = json!(2.0);
        let route = Route::parse(&file(vec![climb])).unwrap();
        assert_eq!(filled(&route, &snapshot())["speeds"], json!([]));
        let long = (1..=ROUTE_CAP as u32 + 1)
            .map(|s| item(s, 16, 6, 47.001, 8.5, 10.0))
            .collect();
        let m = filled(&Route::parse(&file(long)).unwrap(), &snapshot());
        assert_eq!(m["route"].as_array().unwrap().len(), ROUTE_CAP);
        assert_eq!(m["items_truncated"], true);
    }
}
