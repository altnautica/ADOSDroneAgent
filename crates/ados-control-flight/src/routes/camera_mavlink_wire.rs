//! The MAVLink camera routes' answer types: the camera list and a camera
//! write's outcome.

use schemars::JsonSchema;
use serde::Serialize;

use ados_protocol::mavlink::ardupilotmega::{CameraCapFlags, CAMERA_INFORMATION_DATA};

/// One advertised camera, as the list reports it. Fields are in sorted-key
/// order, the order the list has always served them in.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct MavlinkCamera {
    /// The camera definition file URI; empty when the camera has none.
    pub cam_definition_uri: String,
    /// `CAMERA_CAP_FLAGS_CAPTURE_IMAGE`: a capture is accepted.
    pub can_capture_image: bool,
    /// `CAMERA_CAP_FLAGS_CAPTURE_VIDEO`.
    pub can_capture_video: bool,
    /// `CAMERA_CAP_FLAGS_HAS_BASIC_FOCUS`.
    pub can_focus: bool,
    /// `CAMERA_CAP_FLAGS_HAS_BASIC_ZOOM`: a zoom is accepted.
    pub can_zoom: bool,
    /// The MAVLink component the camera answers from; the address a capture or
    /// zoom names.
    pub component_id: u8,
    /// `firmware_version` as sent: `(dev << 24) | (patch << 16) | (minor << 8) | major`.
    pub firmware_version: u32,
    /// The raw `CAMERA_CAP_FLAGS` bitmask.
    pub flags: u32,
    /// Focal length in millimetres (the message's `f32`, widened); `null` when
    /// the camera does not say.
    pub focal_length_mm: Option<f64>,
    /// `CAMERA_CAP_FLAGS_HAS_VIDEO_STREAM`.
    pub has_video_stream: bool,
    pub lens_id: u8,
    pub model: String,
    pub resolution_h: u16,
    pub resolution_v: u16,
    pub vendor: String,
}

impl MavlinkCamera {
    pub(super) fn from_info(component_id: u8, info: &CAMERA_INFORMATION_DATA) -> Self {
        let flags = info.flags;
        let has = |f: CameraCapFlags| flags.contains(f);
        Self {
            cam_definition_uri: text(&info.cam_definition_uri[..]),
            can_capture_image: has(CameraCapFlags::CAMERA_CAP_FLAGS_CAPTURE_IMAGE),
            can_capture_video: has(CameraCapFlags::CAMERA_CAP_FLAGS_CAPTURE_VIDEO),
            can_focus: has(CameraCapFlags::CAMERA_CAP_FLAGS_HAS_BASIC_FOCUS),
            can_zoom: has(CameraCapFlags::CAMERA_CAP_FLAGS_HAS_BASIC_ZOOM),
            component_id,
            firmware_version: info.firmware_version,
            flags: flags.bits(),
            focal_length_mm: (info.focal_length.is_finite() && info.focal_length > 0.0)
                .then_some(f64::from(info.focal_length)),
            has_video_stream: has(CameraCapFlags::CAMERA_CAP_FLAGS_HAS_VIDEO_STREAM),
            lens_id: info.lens_id,
            model: text(&info.model_name),
            resolution_h: info.resolution_h,
            resolution_v: info.resolution_v,
            vendor: text(&info.vendor_name),
        }
    }
}

/// A NUL-padded MAVLink char array as a trimmed string.
fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// The cameras the flight controller's system advertises.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MavlinkCameraList {
    pub cameras: Vec<MavlinkCamera>,
}

/// A camera write's outcome, fields in sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MavlinkCameraCommandResult {
    pub component_id: u8,
    /// The camera took the command (`ACCEPTED` or `IN_PROGRESS`).
    pub ok: bool,
    /// The camera's `MAV_RESULT` name, `TIMEOUT` when no `COMMAND_ACK`
    /// arrived, or `KEEPALIVE` for a zoom keepalive.
    pub result: &'static str,
    /// A `STATUSTEXT` the vehicle sent beside a refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statustext: Option<String>,
}
