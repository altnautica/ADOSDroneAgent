//! The served video legs, read from the video service's `video-streams.json`.
//!
//! The service rewrites the file on every health tick, so a file past its
//! registered window means the service stopped: its legs keep their identity
//! and read as not live, whatever the last tick said.

use std::path::Path;
use std::time::SystemTime;

use ados_protocol::paths;
use ados_protocol::sidecar::{read_fresh_at, Reading};
use serde::Deserialize;

/// One leg the video service serves at `/whep?camera=<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct StreamLeg {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub codec: String,
    /// Whether the leg receives bytes now; `None` before its first sample.
    #[serde(default)]
    pub live: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct Snapshot {
    #[serde(default)]
    streams: Vec<StreamLeg>,
}

/// The legs of the running video service, from its registered sidecar.
pub(crate) fn read_legs() -> Vec<StreamLeg> {
    read_legs_at(&paths::run_path("video-streams"), SystemTime::now())
}

/// The path-injectable core of [`read_legs`]. Empty when there is no readable
/// sidecar; a leg without an id is dropped (nothing can address it).
pub(crate) fn read_legs_at(path: &Path, now: SystemTime) -> Vec<StreamLeg> {
    let window = paths::max_age("video-streams");
    let mut legs = match read_fresh_at::<Snapshot>(path, window, now) {
        Reading::Fresh(s) => s.streams,
        Reading::Stale(s) => s
            .streams
            .into_iter()
            .map(|leg| StreamLeg {
                live: Some(false),
                ..leg
            })
            .collect(),
        Reading::Absent | Reading::Malformed(_) => Vec::new(),
    };
    legs.retain(|leg| !leg.id.is_empty());
    legs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_stopped_video_service_has_no_live_leg() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video-streams.json");
        assert!(read_legs_at(&path, SystemTime::now()).is_empty());

        std::fs::write(
            &path,
            r#"{"version":2,"streams":[
                {"id":"main","role":"eo","codec":"h265","live":true},
                {"id":"ir","role":"ir","codec":"h264"},
                {"role":"nameless","live":true}]}"#,
        )
        .unwrap();
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        let live = |now: SystemTime| -> Vec<(String, Option<bool>)> {
            read_legs_at(&path, now)
                .into_iter()
                .map(|l| (l.id, l.live))
                .collect()
        };
        assert_eq!(
            live(written + Duration::from_secs(1)),
            [("main".to_string(), Some(true)), ("ir".to_string(), None)]
        );
        // Past the window the service is not writing, so nothing is live.
        let window = paths::max_age("video-streams").unwrap();
        assert_eq!(
            live(written + window + Duration::from_secs(1)),
            [
                ("main".to_string(), Some(false)),
                ("ir".to_string(), Some(false))
            ]
        );
    }

    #[test]
    fn a_garbled_sidecar_names_no_leg() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video-streams.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(read_legs_at(&path, SystemTime::now()).is_empty());
    }
}
