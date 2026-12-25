//! Readers for the JSON sidecar files other daemons write under the runtime
//! and config directories.
//!
//! Every reader degrades to `None` on any gap (absent file, read error, parse
//! error, wrong root type) so a route renders "not known" rather than failing.

use std::path::Path;
use std::time::SystemTime;

use serde_json::{Map, Value};

/// The registered sidecar `id` at `path` as an object, or `None` on any gap
/// (absent, past its registered window at `now`, read error, non-object body).
pub fn read_object(path: &Path, id: &str, now: SystemTime) -> Option<Map<String, Value>> {
    ados_protocol::sidecar::read_fresh_from(path, id, now).fresh()
}

/// [`read_object`] plus the best-effort schema-drift warning against the
/// shared contract registry. Never rejects on a version mismatch: a sidecar
/// from an agent of another version still reads.
pub fn read_versioned(path: &Path, id: &str, now: SystemTime) -> Option<Map<String, Value>> {
    let obj = read_object(path, id, now)?;
    warn_on_version_drift(&obj, id);
    Some(obj)
}

/// The best-effort schema-drift warning for a parsed sidecar object.
pub fn warn_on_version_drift(obj: &Map<String, Value>, contract_id: &str) {
    let got = obj.get("version").and_then(Value::as_u64).unwrap_or(0) as u16;
    if let Some(ours) = ados_protocol::contracts::sidecar_version(contract_id) {
        ados_protocol::sidecar::check_sidecar_version(contract_id, got, ours);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_object_handles_absent_list_and_object_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let read = |path: &Path| read_object(path, "bind-state", now);
        assert_eq!(read(&dir.path().join("absent.json")), None);
        let list = dir.path().join("list.json");
        std::fs::write(&list, "[1,2,3]").unwrap();
        assert_eq!(read(&list), None);
        let garbage = dir.path().join("garbage.json");
        std::fs::write(&garbage, "{not json").unwrap();
        assert_eq!(read(&garbage), None);
        let obj = dir.path().join("obj.json");
        std::fs::write(&obj, r#"{"neighbors":[],"version":1}"#).unwrap();
        let written = std::fs::metadata(&obj).unwrap().modified().unwrap();
        let got = read_versioned(&obj, "mesh-state", written).expect("an object body reads");
        assert!(got.contains_key("neighbors"));
        // Past the registered window the writer has stopped, so nothing reads.
        let window = ados_protocol::paths::max_age("mesh-state").unwrap();
        let late = written + window + std::time::Duration::from_secs(1);
        assert_eq!(read_versioned(&obj, "mesh-state", late), None);
    }
}
