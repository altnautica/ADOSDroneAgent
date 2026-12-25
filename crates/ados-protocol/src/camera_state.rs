//! `camera-state.json` sidecar (Contract E): the wire types and the reading side.
//!
//! ados-video writes `/run/ados/camera-state.json` at every pipeline transition
//! (the writer is `ados_video::camera_state::CameraStateSnapshot`). The
//! readers live here so the status surfaces, the cloud heartbeat and the plugin
//! host cannot disagree, and none of them links the video pipeline to read it:
//! [`read_effective_state`] is the camera-pill rule every consumer applies
//! (freshness, the three discovery states, and a failed pipeline overriding
//! `ready`), and [`read_main_stream_live`] is the stricter question "is the
//! pipeline publishing `main` right now", which only a `streaming` stamp
//! answers yes to.

use std::path::Path;

use serde::Serialize;

/// How old a sidecar may be and still describe a LIVE pipeline. The video
/// orchestrator re-stamps it on every health tick, so a stamp this old means
/// many missed ticks: the writer is gone and its last word is no longer the
/// camera's state.
pub const CAMERA_STATE_LIVE_S: f64 = 30.0;

/// Schema version of the `camera-state.json` sidecar. Bump on an incompatible
/// field-set change; a reader compares it best-effort via
/// `crate::sidecar::check_sidecar_version` and reads anyway on a mismatch. Kept
/// in step with the registry in `contracts.toml`.
///
/// v2 adds `pipeline_state`, `pipeline_reason` and `encoder`: discovery and
/// STREAMING are sequential but independent steps of one `start_stream`, and
/// discovery is persisted BEFORE any of the four `StartError` bails. Without
/// the pipeline outcome in the same sidecar, a node whose encoder is missing
/// still publishes a fresh, confident camera card with a model name, and the
/// GCS renders a detected camera as a streaming one.
pub const CAMERA_STATE_SIDECAR_VERSION: u16 = 2;

/// What the streaming pipeline did with the camera that was discovered.
/// `Unknown` is the honest answer before `start_stream` has resolved.
/// `Starting` covers a cold start and the window after the encoder is spawned
/// but before mediamtx holds its publisher on `main`. `Streaming` is stamped
/// only once the orchestrator has seen that publisher, and is re-stamped on
/// every health tick that still finds the path ready with its byte counter
/// advancing, so it means the `main` stream is actually being produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PipelineOutcome {
    Unknown,
    Starting,
    Streaming,
    Error,
    Stopped,
}

/// Discovery state. `error` is set by the caller on a discovery failure;
/// the ready-gate only ever produces `ready` or `missing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CameraState {
    Ready,
    Missing,
    Error,
}

impl CameraState {
    /// The wire string the sidecar carries (`ready` / `missing` / `error`).
    pub fn as_str(self) -> &'static str {
        match self {
            CameraState::Ready => "ready",
            CameraState::Missing => "missing",
            CameraState::Error => "error",
        }
    }
}

/// The camera state a consumer should act on, from a parsed sidecar document.
///
/// `None` when the document carries no positive `updated_at_unix`, is older
/// than `max_age_s` at `now`, or names a state outside `ready | missing |
/// error`. A discovered camera whose pipeline failed reads as
/// [`CameraState::Error`], never `Ready`: discovery alone is not health, and a
/// `ready` over a dead pipeline is a confident answer about frames nobody is
/// producing. Discovery stays authoritative for `missing`.
pub fn effective_state(doc: &serde_json::Value, now: f64, max_age_s: f64) -> Option<CameraState> {
    let updated = doc.get("updated_at_unix")?.as_f64()?;
    if updated <= 0.0 || now - updated > max_age_s {
        return None;
    }
    let state = match doc.get("state")?.as_str()? {
        "ready" => CameraState::Ready,
        "missing" => CameraState::Missing,
        "error" => CameraState::Error,
        _ => return None,
    };
    let failed = doc
        .get("pipeline_state")
        .and_then(serde_json::Value::as_str)
        == Some("error");
    Some(if state == CameraState::Ready && failed {
        CameraState::Error
    } else {
        state
    })
}

/// [`effective_state`] of the sidecar at `path`; `None` also when the file is
/// absent or is not JSON.
pub fn read_effective_state(path: &Path, now: f64, max_age_s: f64) -> Option<CameraState> {
    effective_state(&read_doc(path)?, now, max_age_s)
}

/// Whether the sidecar says the pipeline is publishing the `main` stream now:
/// a fresh stamp (within `max_age_s` of `now`), a discovered camera whose
/// pipeline has not failed, and `pipeline_state: streaming`. A camera that is
/// discovered but not yet published (`starting`), a stopped or unresolved
/// pipeline (`stopped`, `unknown`), a legacy sidecar with no outcome at all and
/// a stale file are all "no stream", whatever discovery says: this is the
/// readiness a consumer that pulls frames off `main` must gate on.
pub fn main_stream_live(doc: &serde_json::Value, now: f64, max_age_s: f64) -> bool {
    effective_state(doc, now, max_age_s) == Some(CameraState::Ready)
        && doc
            .get("pipeline_state")
            .and_then(serde_json::Value::as_str)
            == Some("streaming")
}

/// [`main_stream_live`] of the sidecar at `path`; `false` also when the file is
/// absent or is not JSON.
pub fn read_main_stream_live(path: &Path, now: f64, max_age_s: f64) -> bool {
    read_doc(path).is_some_and(|doc| main_stream_live(&doc, now, max_age_s))
}

/// The sidecar at `path` while the video service still rewrites it.
fn read_doc(path: &Path) -> Option<serde_json::Value> {
    crate::sidecar::read_fresh_from(path, "camera-state", std::time::SystemTime::now()).fresh()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_state_sidecar_version_matches_registry() {
        // The per-file const and the sidecar registry are the two sources of
        // truth for this sidecar's schema version; a drift is caught here.
        assert_eq!(
            CAMERA_STATE_SIDECAR_VERSION,
            crate::contracts::sidecar_version("camera-state").unwrap()
        );
    }

    #[test]
    fn states_render_lowercase() {
        assert_eq!(serde_json::to_value(CameraState::Error).unwrap(), "error");
        assert_eq!(
            serde_json::to_value(PipelineOutcome::Streaming).unwrap(),
            "streaming"
        );
    }

    #[test]
    fn only_a_fresh_streaming_stamp_on_a_discovered_camera_is_a_live_main_stream() {
        let now = 1_700_000_000.0;
        let doc = |state: &str, pipeline: Option<&str>, age: f64| {
            let mut v = serde_json::json!({"state": state, "updated_at_unix": now - age});
            if let Some(p) = pipeline {
                v["pipeline_state"] = serde_json::json!(p);
            }
            v
        };
        assert!(main_stream_live(
            &doc("ready", Some("streaming"), 2.0),
            now,
            CAMERA_STATE_LIVE_S
        ));
        // Spawned but not yet published, stopped, unresolved, failed, or a
        // legacy writer that names no outcome: none of them is a stream.
        for pipeline in [
            Some("starting"),
            Some("stopped"),
            Some("unknown"),
            Some("error"),
            None,
        ] {
            assert!(
                !main_stream_live(&doc("ready", pipeline, 2.0), now, CAMERA_STATE_LIVE_S),
                "{pipeline:?}"
            );
        }
        // A streaming stamp over a camera discovery no longer finds.
        assert!(!main_stream_live(
            &doc("missing", Some("streaming"), 2.0),
            now,
            CAMERA_STATE_LIVE_S
        ));
        // The writer stopped re-stamping.
        assert!(!main_stream_live(
            &doc("ready", Some("streaming"), CAMERA_STATE_LIVE_S + 1.0),
            now,
            CAMERA_STATE_LIVE_S
        ));
    }

    #[test]
    fn a_failed_pipeline_turns_a_discovered_camera_into_an_error() {
        let now = 1_700_000_000.0;
        let doc = serde_json::json!({
            "state": "ready",
            "pipeline_state": "error",
            "updated_at_unix": now - 1.0,
        });
        assert_eq!(
            effective_state(&doc, now, CAMERA_STATE_LIVE_S),
            Some(CameraState::Error)
        );
    }

    #[test]
    fn an_absent_or_unparseable_sidecar_is_no_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("camera-state.json");
        let now = 1_700_000_000.0;
        assert!(!read_main_stream_live(&path, now, CAMERA_STATE_LIVE_S));
        assert_eq!(read_effective_state(&path, now, CAMERA_STATE_LIVE_S), None);
        std::fs::write(&path, "not json").unwrap();
        assert!(!read_main_stream_live(&path, now, CAMERA_STATE_LIVE_S));
        assert_eq!(read_effective_state(&path, now, CAMERA_STATE_LIVE_S), None);
    }
}
