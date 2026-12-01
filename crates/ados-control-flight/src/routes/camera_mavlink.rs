//! The vehicle's MAVLink cameras: list them, take a photo, zoom.
//!
//! A camera that speaks the MAVLink camera protocol (a camera component on the
//! vehicle, or the autopilot's own camera backend) answers
//! `MAV_CMD_REQUEST_MESSAGE(CAMERA_INFORMATION)` with a `CAMERA_INFORMATION`
//! whose `flags` say what it can do. A surface reads that list first and drives
//! Photo and Zoom through the camera when one is advertised; without one it
//! falls back to a local frame grab and digital zoom.
//!
//! - `GET /api/v1/camera/mavlink` → `{"cameras": [...]}`. Each request sends
//!   `MAV_CMD_REQUEST_MESSAGE(259)` to every component of the flight
//!   controller's system and collects the `CAMERA_INFORMATION` answers for a
//!   short window. A camera that answered within the last minute stays listed,
//!   so one lost reply does not make it flicker. No flight controller, an MSP
//!   flight controller, no MAVLink socket or no answer is an empty list, never
//!   an error.
//! - `POST /api/v1/camera/mavlink/capture {"component_id"}` sends
//!   `MAV_CMD_IMAGE_START_CAPTURE` (one image: interval 0, count 1) to that
//!   component.
//! - `POST /api/v1/camera/mavlink/zoom {"component_id", "type", "value"}` sends
//!   `MAV_CMD_SET_CAMERA_ZOOM`: `type` `continuous` (rate -1..1, -1 wide,
//!   1 tele, 0 stops) or `range` (0..100 percent of the camera's range). These
//!   are the two zoom types ArduPilot's camera library accepts; it answers
//!   `DENIED` to a step zoom, so the route takes no `step` (a zoom button
//!   sends a rate on press and 0 on release). A non-zero continuous rate is
//!   held only while its caller keeps it alive: unless another zoom or a
//!   keepalive (the same body with `"keepalive": true`; nothing goes to the
//!   camera, and it is a 409 when no zoom of that component is moving)
//!   arrives within about a second, the agent sends the camera rate 0
//!   itself, so a caller that vanishes mid-hold never drives the lens to its
//!   limit.
//!
//! Both writes answer 200 `{"ok", "result", "component_id"}` once the command
//! was written: `result` is the camera's `MAV_RESULT` name (`ACCEPTED`,
//! `TEMPORARILY_REJECTED`, `DENIED`, `UNSUPPORTED`, `FAILED`, `IN_PROGRESS`,
//! `CANCELLED`) or `TIMEOUT` when no `COMMAND_ACK` arrived; `ok` is true for
//! `ACCEPTED` and `IN_PROGRESS`; a `statustext` the vehicle sent beside a
//! refusal is attached. The ACK is correlated and the send retried exactly as
//! `POST /api/command` does. A component that has not answered
//! `CAMERA_INFORMATION` (the write probes once more before refusing) is a 404;
//! a camera whose flags lack the capability is a 409; a zoom value out of its
//! type's range or component 0 is a 400, a zoom type other than `continuous`
//! or `range` is refused by the body parser; an MSP flight controller a 501;
//! no flight controller or no MAVLink socket a 503.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavMessage, COMMAND_LONG_DATA};
use ados_protocol::mavlink::{self, MavHeader};

use crate::routes::command::ack::{mav_result_name, send_awaiting_ack_from};
use crate::routes::command::{
    AckConfig, AckOutcome, MAV_RESULT_ACCEPTED, MAV_RESULT_IN_PROGRESS, SOURCE_COMPONENT_ID,
    SOURCE_SYSTEM_ID,
};
use ados_control_core::ipc::mavlink_client::SendError;
use ados_control_core::ipc::{FrameRead, MavlinkIpcClient};
use ados_control_core::routes::error::ApiError;
use ados_control_core::state::AppState;

/// The `CAMERA_INFORMATION` message id `MAV_CMD_REQUEST_MESSAGE` asks for.
const MSG_ID_CAMERA_INFORMATION: f32 = 259.0;
/// `CAMERA_ZOOM_TYPE` values (common.xml) ArduPilot accepts.
const ZOOM_TYPE_CONTINUOUS: f32 = 1.0;
const ZOOM_TYPE_RANGE: f32 = 2.0;
/// A camera that answered within this long stays listed and addressable.
const SEEN_TTL: Duration = Duration::from_secs(60);

/// How long the routes wait on the vehicle. Injectable so a test drives short
/// bounds; the daemon uses [`CameraTiming::default`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct CameraTiming {
    /// How long a probe collects `CAMERA_INFORMATION` answers.
    pub(crate) probe_window: Duration,
    /// The `COMMAND_ACK` wait and retry policy of a capture or zoom.
    pub(crate) ack: AckConfig,
    /// A moving continuous zoom with no newer zoom or keepalive this long is
    /// stopped by the agent.
    pub(crate) zoom_deadman: Duration,
}

impl Default for CameraTiming {
    fn default() -> Self {
        Self {
            probe_window: Duration::from_millis(1000),
            ack: AckConfig::default(),
            zoom_deadman: Duration::from_millis(1000),
        }
    }
}

#[path = "camera_mavlink_wire.rs"]
mod wire;
pub use wire::{MavlinkCamera, MavlinkCameraCommandResult, MavlinkCameraList};

/// Each answering camera and when it last answered, by `(system, component)`.
type Seen = BTreeMap<(u8, u8), (MavlinkCamera, Instant)>;

/// A moving continuous zoom: its vehicle system, and the generation of the
/// last zoom or keepalive that armed its deadman.
#[derive(Debug, Clone, Copy)]
struct ZoomHold {
    system: u8,
    generation: u64,
}

/// The cameras that answered, keyed by `(system, component)` so a vehicle
/// that changes its system id never inherits another's cameras, and the
/// moving zooms by component.
#[derive(Clone, Default)]
pub struct MavlinkCameras {
    seen: Arc<parking_lot::Mutex<Seen>>,
    zooms: Arc<parking_lot::Mutex<(u64, BTreeMap<u8, ZoomHold>)>>,
    timing: CameraTiming,
}

/// The MAVLink camera routes' state: the shared app state plus the camera
/// registry. The served router's state hands it to these handlers through
/// axum's `FromRef`.
#[derive(Clone)]
pub struct CameraState {
    pub app: AppState,
    pub mavlink_cameras: MavlinkCameras,
}

impl MavlinkCameras {
    /// The same registry with other wait bounds (tests).
    #[cfg(all(test, unix))]
    pub(crate) fn with_timing(timing: CameraTiming) -> Self {
        Self {
            seen: Arc::default(),
            zooms: Arc::default(),
            timing,
        }
    }

    /// Record a zoom of `component`: a moving one gets a fresh deadman
    /// generation (returned), any other clears the hold.
    fn arm_zoom(&self, system: u8, component: u8, moving: bool) -> Option<u64> {
        let mut zooms = self.zooms.lock();
        if !moving {
            zooms.1.remove(&component);
            return None;
        }
        zooms.0 += 1;
        let generation = zooms.0;
        zooms.1.insert(component, ZoomHold { system, generation });
        Some(generation)
    }

    /// A keepalive of `component`'s moving zoom: its new generation, or None
    /// when nothing of it is moving.
    fn keep_zoom(&self, component: u8) -> Option<u64> {
        let mut zooms = self.zooms.lock();
        zooms.0 += 1;
        let generation = zooms.0;
        let hold = zooms.1.get_mut(&component)?;
        hold.generation = generation;
        Some(generation)
    }

    /// Take `component`'s hold when `generation` is still its latest: the
    /// deadman expired with nothing newer.
    fn expire_zoom(&self, component: u8, generation: u64) -> Option<u8> {
        let mut zooms = self.zooms.lock();
        let hold = *zooms.1.get(&component)?;
        if hold.generation != generation {
            return None;
        }
        zooms.1.remove(&component);
        Some(hold.system)
    }

    fn record(&self, system: u8, found: Vec<MavlinkCamera>) {
        let now = Instant::now();
        let mut seen = self.seen.lock();
        for cam in found {
            seen.insert((system, cam.component_id), (cam, now));
        }
        seen.retain(|_, (_, at)| now.duration_since(*at) <= SEEN_TTL);
    }

    /// The live cameras of `system`, by component id.
    fn current(&self, system: u8) -> Vec<MavlinkCamera> {
        let now = Instant::now();
        self.seen
            .lock()
            .range((system, 0)..=(system, u8::MAX))
            .filter(|(_, (_, at))| now.duration_since(*at) <= SEEN_TTL)
            .map(|(_, (cam, _))| cam.clone())
            .collect()
    }

    fn get(&self, system: u8, component: u8) -> Option<MavlinkCamera> {
        self.current(system)
            .into_iter()
            .find(|c| c.component_id == component)
    }
}

/// The `MAV_CMD_REQUEST_MESSAGE(CAMERA_INFORMATION)` frame to every component
/// of `system`.
fn request_camera_information(system: u8) -> COMMAND_LONG_DATA {
    COMMAND_LONG_DATA {
        target_system: system,
        target_component: 0,
        command: MavCmd::MAV_CMD_REQUEST_MESSAGE,
        confirmation: 0,
        param1: MSG_ID_CAMERA_INFORMATION,
        param2: 0.0,
        param3: 0.0,
        param4: 0.0,
        param5: 0.0,
        param6: 0.0,
        param7: 0.0,
    }
}

/// Ask every component of `system` for its `CAMERA_INFORMATION` and collect the
/// answers for `window`. An unreachable MAVLink socket is the `Err`; a vehicle
/// that does not answer is an empty list.
async fn probe(
    client: &MavlinkIpcClient,
    system: u8,
    window: Duration,
) -> Result<Vec<MavlinkCamera>, SendError> {
    let mut stream = client.open_ack_stream().await?;
    let header = MavHeader {
        system_id: SOURCE_SYSTEM_ID,
        component_id: SOURCE_COMPONENT_ID,
        sequence: 0,
    };
    let frame = mavlink::serialize_v2(
        header,
        &MavMessage::COMMAND_LONG(request_camera_information(system)),
    )
    .map_err(|e| SendError::Io(std::io::Error::other(e.to_string())))?;
    stream.write_frame(&frame).await?;

    let mut found: BTreeMap<u8, MavlinkCamera> = BTreeMap::new();
    let deadline = Instant::now() + window;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match stream.read_frame(deadline - now).await {
            FrameRead::Frame(payload) => {
                if let Ok((h, MavMessage::CAMERA_INFORMATION(info))) = mavlink::parse_any(&payload)
                {
                    if h.system_id == system {
                        found.insert(
                            h.component_id,
                            MavlinkCamera::from_info(h.component_id, &info),
                        );
                    }
                }
            }
            FrameRead::Timeout | FrameRead::Eof => break,
        }
    }
    Ok(found.into_values().collect())
}

/// `GET /api/v1/camera/mavlink` → `{"cameras": [MavlinkCamera, ...]}`, always 200.
pub async fn list_cameras(State(state): State<CameraState>) -> Json<MavlinkCameraList> {
    if !state.app.fc_connected() || state.app.fc_speaks_msp() {
        return Json(MavlinkCameraList {
            cameras: Vec::new(),
        });
    }
    let system = ados_control_core::fc_target::fc_target(&state.app).0;
    let registry = &state.mavlink_cameras;
    match probe(&state.app.mavlink, system, registry.timing.probe_window).await {
        Ok(found) => registry.record(system, found),
        Err(e) => tracing::debug!(error = %e, "camera information probe not sent"),
    }
    Json(MavlinkCameraList {
        cameras: registry.current(system),
    })
}

/// What a write needs the camera to advertise.
#[derive(Debug, Clone, Copy)]
enum Needs {
    Capture,
    Zoom,
}

/// Why a write is refused before any send: the status and the `detail`.
type Refusal = (StatusCode, String);

/// A refusal as the `{"detail"}` error it answers with.
fn refused((status, why): Refusal) -> ApiError {
    ApiError::detail(status, why)
}

/// Gate a write and resolve its camera: the flight controller, the component,
/// and the capability. Returns the vehicle system id, or the refusal.
async fn resolve(state: &CameraState, component: u8, needs: Needs) -> Result<u8, Refusal> {
    let refuse = |status: StatusCode, why: &str| Err((status, why.to_string()));
    if !state.app.fc_connected() {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "FC not connected");
    }
    if state.app.fc_speaks_msp() {
        return refuse(
            StatusCode::NOT_IMPLEMENTED,
            "this flight controller speaks MSP (Betaflight/iNav); MAVLink \
             camera commands do not apply to it",
        );
    }
    if component == 0 {
        return refuse(
            StatusCode::BAD_REQUEST,
            "component_id must name one camera (1-255)",
        );
    }
    let system = ados_control_core::fc_target::fc_target(&state.app).0;
    let registry = &state.mavlink_cameras;
    let camera = match registry.get(system, component) {
        Some(cam) => cam,
        None => {
            match probe(&state.app.mavlink, system, registry.timing.probe_window).await {
                Ok(found) => registry.record(system, found),
                Err(e) => {
                    tracing::warn!(error = %e, "camera information probe not sent");
                    return refuse(StatusCode::SERVICE_UNAVAILABLE, "No MAVLink connection");
                }
            }
            match registry.get(system, component) {
                Some(cam) => cam,
                None => {
                    return refuse(
                        StatusCode::NOT_FOUND,
                        &format!("no MAVLink camera answers at component {component}"),
                    )
                }
            }
        }
    };
    let (capable, what) = match needs {
        Needs::Capture => (camera.can_capture_image, "image capture"),
        Needs::Zoom => (camera.can_zoom, "zoom"),
    };
    if !capable {
        return refuse(
            StatusCode::CONFLICT,
            &format!("the camera at component {component} does not advertise {what}"),
        );
    }
    Ok(system)
}

/// Send `long` and answer `{"ok", "result", "component_id", "statustext"?}`.
/// The ACK must come from the addressed camera component, so concurrent writes
/// to two cameras of one vehicle never take each other's answer. `resend`
/// false sends once: a resent capture whose ACK was lost shoots twice.
async fn send(
    state: &CameraState,
    long: COMMAND_LONG_DATA,
    resend: bool,
) -> Result<Json<MavlinkCameraCommandResult>, ApiError> {
    let component = long.target_component;
    let mut ack = state.mavlink_cameras.timing.ack;
    if !resend {
        ack.retries = 0;
    }
    match send_awaiting_ack_from(&state.app.mavlink, &long, &ack, Some(component)).await {
        Ok(AckOutcome::Acked { result, statustext }) => Ok(Json(MavlinkCameraCommandResult {
            component_id: component,
            ok: result == MAV_RESULT_ACCEPTED || result == MAV_RESULT_IN_PROGRESS,
            result: mav_result_name(result),
            statustext,
        })),
        Ok(AckOutcome::NoAck) => Ok(Json(MavlinkCameraCommandResult {
            component_id: component,
            ok: false,
            result: "TIMEOUT",
            statustext: None,
        })),
        Err(e) => {
            tracing::warn!(error = %e, command = ?long.command, "camera command not sent");
            Err(ApiError::detail(
                StatusCode::SERVICE_UNAVAILABLE,
                "No MAVLink connection",
            ))
        }
    }
}

/// A `COMMAND_LONG` to one camera component.
fn camera_command(target: (u8, u8), command: MavCmd, params: [f32; 7]) -> COMMAND_LONG_DATA {
    let [param1, param2, param3, param4, param5, param6, param7] = params;
    COMMAND_LONG_DATA {
        target_system: target.0,
        target_component: target.1,
        command,
        confirmation: 0,
        param1,
        param2,
        param3,
        param4,
        param5,
        param6,
        param7,
    }
}

/// The `POST /api/v1/camera/mavlink/capture` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CaptureRequest {
    pub component_id: u8,
}

/// `MAV_CMD_IMAGE_START_CAPTURE` for one image: every camera of the addressed
/// component (id 0), interval 0, count 1, no sequence number.
fn capture_command(target: (u8, u8)) -> COMMAND_LONG_DATA {
    camera_command(
        target,
        MavCmd::MAV_CMD_IMAGE_START_CAPTURE,
        [0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0],
    )
}

/// `POST /api/v1/camera/mavlink/capture`: one still image on the camera.
pub async fn post_capture(
    State(state): State<CameraState>,
    Json(req): Json<CaptureRequest>,
) -> Result<Json<MavlinkCameraCommandResult>, ApiError> {
    let system = resolve(&state, req.component_id, Needs::Capture)
        .await
        .map_err(refused)?;
    send(&state, capture_command((system, req.component_id)), false).await
}

#[path = "camera_mavlink_zoom.rs"]
mod zoom;
pub use zoom::{post_zoom, ZoomRequest, ZoomType};

#[cfg(all(test, unix))]
#[path = "camera_mavlink_tests.rs"]
mod tests;
