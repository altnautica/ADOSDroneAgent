//! The mission route the scene draws, from the router's mission mirror.
//!
//! The state snapshot names the mirrored mission by its `rev`; its items are in
//! the file the router writes before it publishes that `rev`. The file is read
//! only when the `rev` changes, and used only when it is of that `rev`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ados_protocol::sidecar::read_fresh_from;
use serde::Deserialize;
use serde_json::Value;

use super::scene::MissionItem;

/// The mission commands whose `x`/`y`/`z` are a place to fly to.
const NAV_COMMANDS: [u16; 8] = [16, 17, 18, 19, 21, 22, 31, 82];
/// The most items the route carries.
const ROUTE_CAP: usize = 256;
/// How long before a file that was missing or of another revision is read
/// again.
const RETRY: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
struct MirrorFile {
    rev: u64,
    /// `null` before the router has mirrored anything.
    home_slot: Option<bool>,
    items: Vec<MirrorItem>,
}

/// The parts of a mirrored item the scene needs. A non-finite altitude is
/// `null` in the file.
#[derive(Deserialize)]
struct MirrorItem {
    seq: u16,
    command: u16,
    frame: u8,
    x: i32,
    y: i32,
    z: Option<f64>,
}

/// The navigation items in a mirror file; `None` when it is of a revision other
/// than `rev`.
fn route_of(file: MirrorFile, rev: u64) -> Option<Arc<[MissionItem]>> {
    if file.rev != rev {
        return None;
    }
    let home_slot = file.home_slot == Some(true);
    Some(
        file.items
            .iter()
            .filter(|i| !(home_slot && i.seq == 0) && NAV_COMMANDS.contains(&i.command))
            .filter_map(|i| {
                Some(MissionItem {
                    seq: i.seq,
                    frame: i.frame,
                    lat_e7: i.x,
                    lon_e7: i.y,
                    alt_m: i.z?,
                })
            })
            .take(ROUTE_CAP)
            .collect(),
    )
}

/// The route of the mission the router mirrors now.
pub(super) struct RouteLoader {
    path: PathBuf,
    /// The revision `items` is of.
    rev: Option<u64>,
    items: Arc<[MissionItem]>,
    /// The revision last looked for without finding it, and when.
    missed: Option<(u64, Instant)>,
}

impl RouteLoader {
    pub fn new(run_dir: &Path) -> Self {
        Self {
            path: run_dir.join(ados_protocol::paths::MISSION_MIRROR_JSON),
            rev: None,
            items: Arc::default(),
            missed: None,
        }
    }

    /// Drop the route. A restarted router counts `rev` from zero again, so a
    /// route is not kept across a time nobody followed the snapshot.
    pub fn clear(&mut self) {
        self.rev = None;
        self.items = Arc::default();
    }

    /// The items of the mission `snapshot` names; empty while there is none or
    /// its file cannot be read.
    pub fn follow(&mut self, now: Instant, snapshot: &Value) -> Arc<[MissionItem]> {
        let rev = snapshot
            .get("mission")
            .and_then(|m| m.get("rev"))
            .and_then(Value::as_u64);
        if rev == self.rev {
            return self.items.clone();
        }
        self.clear();
        let Some(rev) = rev else {
            return self.items.clone();
        };
        let waiting = self
            .missed
            .is_some_and(|(r, at)| r == rev && now.saturating_duration_since(at) < RETRY);
        if waiting {
            return self.items.clone();
        }
        let mirror = read_fresh_from(&self.path, "mission-mirror", SystemTime::now()).fresh();
        match mirror.and_then(|file| route_of(file, rev)) {
            Some(items) => {
                self.rev = Some(rev);
                self.items = items;
                self.missed = None;
            }
            None => {
                tracing::debug!(rev, "ar_mission_mirror_unreadable");
                self.missed = Some((rev, now));
            }
        }
        self.items.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(seq: u16, command: u16, z: Value) -> Value {
        json!({"param1": null, "x": 470_000_000, "y": 85_000_000, "z": z, "seq": seq,
               "command": command, "frame": 3, "current": 0, "autocontinue": 1,
               "mission_type": 0})
    }

    fn file(rev: u64, home_slot: bool, items: &[Value]) -> String {
        json!({"rev": rev, "present": true, "count": items.len(), "home_slot": home_slot,
               "items": items})
        .to_string()
    }

    fn parse(text: &str, rev: u64) -> Option<Arc<[MissionItem]>> {
        route_of(serde_json::from_str(text).unwrap(), rev)
    }

    fn seqs(items: &[MissionItem]) -> Vec<u16> {
        items.iter().map(|i| i.seq).collect()
    }

    #[test]
    fn only_places_to_fly_to_are_on_the_route() {
        let items = [
            item(0, 16, json!(400.0)),
            item(1, 22, json!(10.0)),
            item(2, 178, json!(0.0)),
            item(3, 16, Value::Null),
            item(4, 21, json!(0.0)),
        ];
        assert_eq!(seqs(&parse(&file(3, true, &items), 3).unwrap()), [1, 4]);
        // Without a home slot the first item is flown.
        assert_eq!(seqs(&parse(&file(3, false, &items), 3).unwrap()), [0, 1, 4]);
        assert_eq!(parse(&file(3, true, &items), 4), None, "another revision");
        let long: Vec<Value> = (1..400).map(|s| item(s, 16, json!(5.0))).collect();
        assert_eq!(parse(&file(3, true, &long), 3).unwrap().len(), ROUTE_CAP);
    }

    #[test]
    fn the_route_follows_the_snapshots_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ados_protocol::paths::MISSION_MIRROR_JSON);
        let snap = |rev: u64| json!({"mission": {"state": "loaded", "rev": rev}});
        let mut loader = RouteLoader::new(dir.path());
        let t0 = Instant::now();
        assert!(loader.follow(t0, &snap(1)).is_empty(), "no file yet");

        // The file is there, but the miss is not retried at once.
        std::fs::write(&path, file(1, true, &[item(1, 16, json!(5.0))])).unwrap();
        assert!(loader.follow(t0, &snap(1)).is_empty());
        let t1 = t0 + RETRY;
        assert_eq!(seqs(&loader.follow(t1, &snap(1))), [1]);

        // The same revision is not read again.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(seqs(&loader.follow(t1, &snap(1))), [1]);

        // A new revision never draws the old route.
        assert!(loader.follow(t1, &snap(2)).is_empty());
        let two = [item(1, 16, json!(5.0)), item(2, 16, json!(5.0))];
        std::fs::write(&path, file(3, true, &two)).unwrap();
        assert_eq!(seqs(&loader.follow(t1, &snap(3))), [1, 2]);
        assert!(loader.follow(t1, &json!({"mission": null})).is_empty());
    }
}
