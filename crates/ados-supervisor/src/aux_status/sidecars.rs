//! The camera, video and board sidecar readers the status producer samples.

use ados_link_model::encoder::ROLE_GRID;

use super::*;

/// Read the current camera state, staleness-gated through the shared
/// [`ados_protocol::camera_state::read_effective_state`] reader.
///
/// A lingering sidecar from a stopped pipeline must not keep advertising a
/// camera as ready, so an un-refreshed file reads as unknown rather than as its
/// last value, and a discovered camera over a failed pipeline reads as `error`.
pub(super) fn read_camera_state(path: impl AsRef<Path>, now: f64) -> Option<String> {
    read_effective_state(path.as_ref(), now, CAMERA_STATE_LIVE_S)
        .map(|state| state.as_str().to_string())
}

/// Derive a one-word video state from the streams sidecar, staleness-gated.
///
/// The sidecar carries per-leg liveness, so this reports what is actually
/// happening rather than merely that a pipeline was configured: `streaming` when
/// at least one leg is receiving, `degraded` when every leg that reported
/// liveness is flat, and `idle` when legs exist but none reported. An absent or
/// stale sidecar reads as unknown, never as `stopped` — the producer does not
/// know the pipeline stopped, only that nobody said otherwise.
/// How many video legs the streams sidecar advertises, staleness-gated.
///
/// This is the only way a ground station learns that the drone it relays serves
/// more than one camera: the radio carries no IP, so the ground node cannot ask.
/// An absent or stale sidecar reads as `None` (unknown), never as one leg — a
/// pod shipping two concurrent legs must not be reported as single-camera
/// merely because nobody could read the file.
pub(super) fn read_video_leg_count(path: impl AsRef<Path>, now: f64) -> Option<u8> {
    let doc = read_video_streams(path.as_ref())?;
    let updated = doc.get("updated_at_unix").and_then(Value::as_f64)?;
    if updated <= 0.0 || now - updated > VIDEO_STREAMS_STALE_S {
        return None;
    }
    let streams = doc.get("streams").and_then(Value::as_array)?;
    // The second encode of a dual-encode drone is the primary camera again.
    let second_encode = |s: &&Value| s.get("role").and_then(Value::as_str) == Some(ROLE_GRID);
    let cameras = streams.iter().filter(|s| !second_encode(s)).count();
    u8::try_from(cameras).ok()
}

/// The streams sidecar while the video service still rewrites it.
fn read_video_streams(path: &Path) -> Option<Value> {
    ados_protocol::sidecar::read_fresh_from(path, "video-streams", std::time::SystemTime::now())
        .fresh()
}

pub(super) fn read_video_state(path: impl AsRef<Path>, now: f64) -> Option<String> {
    let doc = read_video_streams(path.as_ref())?;
    let updated = doc.get("updated_at_unix").and_then(Value::as_f64)?;
    if updated <= 0.0 || now - updated > VIDEO_STREAMS_STALE_S {
        return None;
    }
    let streams = doc.get("streams").and_then(Value::as_array)?;
    if streams.is_empty() {
        return None;
    }
    let live: Vec<bool> = streams
        .iter()
        .filter_map(|s| s.get("live").and_then(Value::as_bool))
        .collect();
    Some(
        if live.iter().any(|l| *l) {
            "streaming"
        } else if live.is_empty() {
            "idle"
        } else {
            "degraded"
        }
        .to_string(),
    )
}

/// Read the board descriptors from the board sidecar: name, SoC, tier.
pub(super) fn read_board(path: impl AsRef<Path>) -> (Option<String>, Option<String>, Option<u8>) {
    let Some(fp) = ados_hal_probe::board_sidecar::read_sidecar(path.as_ref()) else {
        return (None, None, None);
    };
    let non_empty = |v: String| (!v.is_empty()).then_some(v);
    (
        non_empty(fp.name),
        non_empty(fp.soc),
        u8::try_from(fp.tier).ok(),
    )
}
