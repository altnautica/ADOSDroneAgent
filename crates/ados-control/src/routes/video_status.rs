//! Video pipeline status reads: **`GET /api/video`** and **`GET /api/video/cameras`**.
//!
//! - **`GET /api/video`** reports what this node can observe of its pipeline:
//!   the cameras the HAL enumeration found, whether mediamtx has a live
//!   publisher on the primary `main` path, which media tools are installed, and
//!   the WHEP/HLS URLs. The URLs address `main`, so they are advertised only when
//!   `main` itself is live (`ready` with a `source`). A different path being
//!   ready never stands in for it, and an absent `main` is not ready. A node
//!   whose encoders read captured cameras off the frame bus adds `framebus`:
//!   per camera, frames written to the encoder, frames skipped on the way,
//!   ring slots reused before they were read, queue overflows and the
//!   de-jitter hold (from the pipeline sidecar, while it is fresh).
//! - **`GET /api/video/cameras`** lists the same discovered devices in the
//!   compact enumeration shape.
//!
//! Both read the discovery sidecar the HAL enumeration writes, the same source
//! the camera roster reconciles. `assignments` is always `{}`: role bindings
//! live in the roster (`GET /api/video/roster`), not here. Guaranteed 200.

use std::collections::BTreeMap;

use ados_protocol::video_status::{
    main_path, mediamtx_whep_serving, path_ready, read_paths_list, read_pipeline_outcome,
};
use ados_video::mediamtx::DEFAULT_WEBRTC_PORT;
use axum::Json;
use serde::Serialize;
use serde_json::{json, Map, Number, Value};

use crate::routes::camera_config::discovered_camera_entries;
use crate::routes::status::{binary_path, VIDEO_DEPENDENCIES};
use ados_control_gs::routes::gs_recording;

/// The primary stream's WHEP endpoint on this front (addresses mediamtx `main`).
const PRIMARY_WHEP_URL: &str = "/whep";
/// The primary stream's HLS playlist on this front.
const PRIMARY_HLS_URL: &str = "/hls/main/index.m3u8";

/// `GET /api/video`. Fields of every object here are in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoStatus {
    pub cameras: DiscoveredCameras,
    /// Whether video is being written to the recording right now; false while a
    /// wanted recording waits for the stream or for free space, null when the
    /// recorder did not answer.
    pub capturing: Option<bool>,
    /// Per media tool, whether it is installed and where.
    pub dependencies: BTreeMap<String, VideoDependency>,
    /// Per camera frame-bus feed counters, from a fresh pipeline sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framebus: Option<Value>,
    /// The primary HLS playlist, only while `main` is live.
    pub hls_url: Option<String>,
    pub mediamtx: MediamtxStatus,
    /// Whether this node is recording its `main` stream; null when the
    /// recorder did not answer.
    pub recording: Option<bool>,
    /// The file being recorded, only while recording.
    pub recording_filename: Option<String>,
    pub state: VideoPipelineState,
    /// The primary WHEP endpoint, only while `main` is live.
    pub whep_url: Option<String>,
}

/// The cameras the HAL enumeration found, as its discovery sidecar lists them.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DiscoveredCameras {
    /// Always empty: role bindings live in the roster.
    pub assignments: BTreeMap<String, String>,
    /// The discovery sidecar's camera entries.
    pub cameras: Vec<Map<String, Value>>,
}

/// Whether the primary `main` stream is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoPipelineState {
    Running,
    NotInitialized,
}

/// mediamtx as seen from this node. The stream fields are present only while
/// `main` is live.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MediamtxStatus {
    /// Readers attached to `main`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readers: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_name: Option<String>,
    /// `main`'s tracks as mediamtx reports them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Value>,
    pub webrtc_port: u16,
}

/// One media tool on `PATH`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoDependency {
    pub found: bool,
    pub path: Option<String>,
}

/// How long the recorder has to report its state.
const RECORDER_ANSWER: std::time::Duration = std::time::Duration::from_millis(500);

/// `GET /api/video` → `{state, cameras, mediamtx, whep_url, hls_url, dependencies,
/// recording, capturing, recording_filename, framebus?}`.
pub async fn get_video_status() -> Json<VideoStatus> {
    let list = read_paths_list().await;
    // An answering management API proves mediamtx is up. When it does not answer,
    // a bound WHEP endpoint is the credential-free liveness signal. Neither proves frames flow.
    let running = list.is_some() || mediamtx_whep_serving().await;
    let mut body = build_video_status(
        list.as_ref(),
        running,
        discovered_camera_entries(),
        dependencies(),
    );
    // The frame-bus feed counters (frames skipped on the way to the encoder),
    // when a fresh pipeline sidecar carries them.
    body.framebus = read_pipeline_outcome().framebus;
    // The recorder's lock is held while it starts or stops ffmpeg.
    let recorder = gs_recording::recorder();
    let view = gs_recording::recording_view(&recorder);
    if let Ok(view) = tokio::time::timeout(RECORDER_ANSWER, view).await {
        body.recording = Some(view.recording);
        body.capturing = Some(view.capturing);
        body.recording_filename = view.current_filename;
    }
    Json(body)
}

/// The `GET /api/video` body from the probe results. Pure, so the readiness rule
/// is testable without a live mediamtx.
fn build_video_status(
    paths_list: Option<&Value>,
    mediamtx_running: bool,
    cameras: Vec<Map<String, Value>>,
    dependencies: BTreeMap<String, VideoDependency>,
) -> VideoStatus {
    let cameras = DiscoveredCameras {
        assignments: BTreeMap::new(),
        cameras,
    };
    match paths_list.and_then(main_path).filter(|p| path_ready(p)) {
        Some(main) => VideoStatus {
            cameras,
            capturing: None,
            dependencies,
            framebus: None,
            hls_url: Some(PRIMARY_HLS_URL.into()),
            mediamtx: MediamtxStatus {
                readers: Some(
                    main.get("readers")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len),
                ),
                ready: Some(true),
                running: true,
                stream_name: Some("main".into()),
                tracks: Some(main.get("tracks").cloned().unwrap_or_else(|| json!([]))),
                webrtc_port: DEFAULT_WEBRTC_PORT,
            },
            recording: None,
            recording_filename: None,
            state: VideoPipelineState::Running,
            whep_url: Some(PRIMARY_WHEP_URL.into()),
        },
        None => VideoStatus {
            cameras,
            capturing: None,
            dependencies,
            framebus: None,
            hls_url: None,
            mediamtx: MediamtxStatus {
                readers: None,
                ready: None,
                running: mediamtx_running,
                stream_name: None,
                tracks: None,
                webrtc_port: DEFAULT_WEBRTC_PORT,
            },
            recording: None,
            recording_filename: None,
            state: VideoPipelineState::NotInitialized,
            whep_url: None,
        },
    }
}

/// `{name: {found, path}}` for each media tool, resolved on `PATH`.
fn dependencies() -> BTreeMap<String, VideoDependency> {
    VIDEO_DEPENDENCIES
        .iter()
        .map(|name| {
            let path = binary_path(name);
            (
                name.to_string(),
                VideoDependency {
                    found: path.is_some(),
                    path: path.map(|p| p.to_string_lossy().into_owned()),
                },
            )
        })
        .collect()
}

/// `GET /api/video/cameras`: the discovered devices in the compact
/// enumeration shape.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoCameraList {
    /// Always empty: role bindings live in the roster.
    pub assignments: BTreeMap<String, String>,
    pub cameras: Vec<VideoCameraRow>,
}

/// One discovered device. A field the sidecar lacks reads as `""` / `0`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoCameraRow {
    pub device_path: String,
    pub height: Number,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub width: Number,
}

/// `GET /api/video/cameras` →
/// `{cameras: [{device_path, type, label, width, height}], assignments: {}}`.
pub async fn get_video_camera_list() -> Json<VideoCameraList> {
    Json(camera_list(&discovered_camera_entries()))
}

/// Project discovered devices into the compact enumeration rows. A field the
/// sidecar lacks reads as the HAL default (`""` / `0`).
fn camera_list(entries: &[Map<String, Value>]) -> VideoCameraList {
    let text = |c: &Map<String, Value>, key: &str| {
        c.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let number = |c: &Map<String, Value>, key: &str| match c.get(key) {
        Some(Value::Number(n)) => n.clone(),
        _ => Number::from(0),
    };
    let cameras = entries
        .iter()
        .map(|c| VideoCameraRow {
            device_path: text(c, "device_path"),
            height: number(c, "height"),
            label: text(c, "name"),
            kind: text(c, "type"),
            width: number(c, "width"),
        })
        .collect();
    VideoCameraList {
        assignments: BTreeMap::new(),
        cameras,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_secondary_path_does_not_make_the_primary_stream_running() {
        let list = json!({"items": [
            {"name": "eo_wide", "ready": true, "source": {"type": "rpiCameraSource"},
             "tracks": ["H264"], "readers": []},
        ]});
        let body = build_video_status(Some(&list), true, vec![], BTreeMap::new());
        let wire = serde_json::to_string(&body).unwrap();
        assert_eq!(
            wire,
            format!(
                r#"{{"cameras":{{"assignments":{{}},"cameras":[]}},"capturing":null,"dependencies":{{}},"hls_url":null,"mediamtx":{{"running":true,"webrtc_port":{DEFAULT_WEBRTC_PORT}}},"recording":null,"recording_filename":null,"state":"not_initialized","whep_url":null}}"#
            )
        );
        let body = serde_json::to_value(&body).unwrap();
        assert_eq!(body["state"], "not_initialized");
        assert_eq!(body["whep_url"], Value::Null);
        assert_eq!(body["hls_url"], Value::Null);
        assert_eq!(body["mediamtx"]["running"], true);
    }

    #[test]
    fn a_live_main_path_is_running_with_the_primary_urls() {
        let list = json!({"items": [
            {"name": "ir", "ready": false, "source": null},
            {"name": "main", "ready": true, "source": {"type": "rtspSession"},
             "tracks": ["H264"], "readers": [{"type": "webRTCSession"}]},
        ]});
        let mut deps = BTreeMap::new();
        deps.insert(
            "ffmpeg".to_string(),
            VideoDependency {
                found: false,
                path: None,
            },
        );
        let mut body = build_video_status(Some(&list), true, vec![], deps);
        body.framebus = Some(json!({"cam0": {"written": 1}}));
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            format!(
                r#"{{"cameras":{{"assignments":{{}},"cameras":[]}},"capturing":null,"dependencies":{{"ffmpeg":{{"found":false,"path":null}}}},"framebus":{{"cam0":{{"written":1}}}},"hls_url":"/hls/main/index.m3u8","mediamtx":{{"readers":1,"ready":true,"running":true,"stream_name":"main","tracks":["H264"],"webrtc_port":{DEFAULT_WEBRTC_PORT}}},"recording":null,"recording_filename":null,"state":"running","whep_url":"/whep"}}"#
            )
        );
        let body = serde_json::to_value(&body).unwrap();
        assert_eq!(body["state"], "running");
        assert_eq!(body["whep_url"], "/whep");
        assert_eq!(body["hls_url"], "/hls/main/index.m3u8");
        assert_eq!(body["mediamtx"]["readers"], 1);
        assert_eq!(body["mediamtx"]["tracks"], json!(["H264"]));
    }

    #[test]
    fn the_camera_list_keeps_its_wire_bytes() {
        let Value::Object(entry) = json!({"device_path": "/dev/video0", "type": "csi",
            "name": "imx219", "width": 1920, "height": 1080.5})
        else {
            unreachable!()
        };
        let list = camera_list(&[entry, Map::new()]);
        assert_eq!(
            serde_json::to_string(&list).unwrap(),
            r#"{"assignments":{},"cameras":[{"device_path":"/dev/video0","height":1080.5,"label":"imx219","type":"csi","width":1920},{"device_path":"","height":0,"label":"","type":"","width":0}]}"#
        );
    }
}
