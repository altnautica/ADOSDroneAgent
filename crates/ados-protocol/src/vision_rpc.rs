//! The `args` of the plugin-facing vision requests the engine serves on
//! `vision.sock`, and the reply `vision.infer` returns.
//!
//! A plugin's vision request crosses three parties: the SDK builds it, the
//! plugin host forwards it to the engine, and the engine decodes it. Each shape
//! lives here once, so the Rust SDK and the engine build and read the same
//! bytes; the Python SDK mirrors them field for field.
//!
//! The host stamps the calling plugin's id into `vision.register_model` and
//! `vision.infer` as a string [`OWNER_FIELD`] before forwarding, so the engine
//! keeps each plugin's models apart. A plugin never sets it: the host replaces
//! whatever the request carried. When the host stops serving a plugin it sends
//! [`UNREGISTER_OWNER`] `{owner}` so the engine drops that plugin's models.
//!
//! A contract payload rides as a msgpack binary field holding its
//! [`crate::framebus`] encoding — the form the engine's own pushes already use
//! (`vision.deliver {descriptor}`, `vision.deliver_detection {batch}`) — so it
//! crosses byte for byte and its version is checked where it is decoded:
//!
//! | method | args |
//! |---|---|
//! | `vision.publish_detection` | `{batch: bin(DetectionBatch)}` |
//! | `vision.register_model` | `{model: bin(ModelMetadata)}` |
//! | `vision.infer` | `{model_id: str, descriptor: bin(FrameDescriptor)}`; reply `{batch: bin(DetectionBatch)}` |
//! | `vision.designate_track` | `{camera_id: str, bbox: {x, y, width, height}, class_label?: str, confidence?: num, track_id?: int, continue?: bool, motion_lease?: bool, owner?: str}` |
//! | `vision.request_detection` | `{camera_id: str, hold_ms: int 0..=60000, kind?: "detection"\|"depth"\|"surfaces", owner: str}`; reply `{kind, camera_id, detecting: bool, until_ms: int\|nil}` |
//!
//! `vision.designate_track` is a flat map instead, because the control plane's
//! click-to-follow route sends the same request built from the operator's JSON
//! pick. `continue` asks to keep the operator's designation through a loss: the
//! box is the subject the operator chose, seen again. The host stamps
//! [`MOTION_LEASE_FIELD`] on every plugin's request ([`with_designator`]), and
//! the engine honours `continue` only with it. `vision.request_detection` is flat
//! for the same reason; a plugin's `owner` is stamped by the host, the control
//! plane names its own.

use rmpv::Value;
use thiserror::Error;

use crate::framebus::{BoundingBox, Detection, DetectionBatch, FrameDescriptor, ModelMetadata};

mod demand;
pub use demand::{
    decode_request_detection, decode_request_detection_reply, request_demand_args,
    request_detection_args, request_detection_reply, DemandKind, DetectionDemandReply,
    RequestDetection, MAX_DETECTION_HOLD_MS,
};

/// The group that may read the camera frame rings in `/dev/shm`. The engine
/// creates each ring `0640` in this group; a plugin unit joins it only while
/// its `vision.frame.read` grant is held.
pub const VISION_READERS_GROUP: &str = "ados-vision-readers";

/// The args field carrying the plugin id the host stamped on a request.
pub const OWNER_FIELD: &str = "owner";

/// The `vision.designate_track` field asking to continue the operator's
/// designation on this box rather than start one of the plugin's own.
pub const CONTINUE_FIELD: &str = "continue";

/// The `vision.designate_track` field the host stamps: whether the calling
/// plugin holds the pilot's motion lease.
pub const MOTION_LEASE_FIELD: &str = "motion_lease";

/// Host-to-engine request dropping every model one plugin registered. Not a
/// plugin-facing method: no capability maps to it and the host never routes a
/// plugin's request to it.
pub const UNREGISTER_OWNER: &str = "vision.unregister_owner";

/// `args` with [`OWNER_FIELD`] set to `owner`, replacing any value the caller
/// put there. Non-map args come back as `{owner}` alone, which the engine then
/// refuses for the missing payload.
pub fn with_owner(args: &Value, owner: &str) -> Value {
    stamped(args, OWNER_FIELD, Value::from(owner))
}

/// A plugin's `vision.designate_track` args as the host forwards them:
/// [`with_owner`], and [`MOTION_LEASE_FIELD`] set to whether the plugin holds
/// the pilot's motion lease, replacing any value the plugin put there.
pub fn with_designator(args: &Value, owner: &str, motion_lease: bool) -> Value {
    stamped(
        &with_owner(args, owner),
        MOTION_LEASE_FIELD,
        Value::Boolean(motion_lease),
    )
}

/// `args` with `key` set to `value`, replacing any the caller put there.
fn stamped(args: &Value, key: &str, value: Value) -> Value {
    let mut entries: Vec<(Value, Value)> = match args {
        Value::Map(entries) => entries
            .iter()
            .filter(|(k, _)| k.as_str() != Some(key))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    entries.push((Value::from(key), value));
    Value::Map(entries)
}

/// The non-empty [`OWNER_FIELD`] a request carries.
pub fn owner_of(args: &Value) -> Result<&str, VisionArgsError> {
    field(args, OWNER_FIELD)?
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| decode_err(OWNER_FIELD, "not a non-empty string"))
}

/// [`UNREGISTER_OWNER`] args: `{owner}`.
pub fn unregister_owner_args(owner: &str) -> Value {
    map(vec![(OWNER_FIELD, Value::from(owner))])
}

/// The id a plugin's model or published batch carries on the engine: the
/// plugin's own id under its namespace (`<plugin_id>/<id>`), so a plugin can
/// neither replace nor pose as the engine's configured models or another
/// plugin's. An id the plugin already namespaced is kept as is.
pub fn owned_model_id(owner: &str, id: &str) -> String {
    match id
        .strip_prefix(owner)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(_) => id.to_string(),
        None => format!("{owner}/{id}"),
    }
}

/// Whether a model id is a plugin's ([`owned_model_id`]; the engine's own
/// never hold a `/`): its batches are the plugin's claims, not the tracker's.
pub fn is_owned_model_id(id: &str) -> bool {
    id.contains('/')
}

/// A vision request or reply that does not have its method's shape.
#[derive(Debug, Error)]
pub enum VisionArgsError {
    #[error("vision args are not a map")]
    NotAMap,
    #[error("missing `{0}`")]
    Missing(&'static str),
    #[error("`{field}` does not decode: {reason}")]
    Decode { field: &'static str, reason: String },
    #[error("`{field}` does not encode: {reason}")]
    Encode { field: &'static str, reason: String },
}

/// `vision.publish_detection` args: `{batch}`.
pub fn publish_detection_args(batch: &DetectionBatch) -> Result<Value, VisionArgsError> {
    Ok(map(vec![("batch", blob("batch", batch.to_msgpack())?)]))
}

/// Decode `vision.publish_detection` args, rejecting a batch whose version
/// this build does not speak.
pub fn decode_publish_detection(args: &Value) -> Result<DetectionBatch, VisionArgsError> {
    DetectionBatch::from_msgpack(binary(args, "batch")?).map_err(|e| decode_err("batch", e))
}

/// `vision.register_model` args: `{model}`.
pub fn register_model_args(model: &ModelMetadata) -> Result<Value, VisionArgsError> {
    Ok(map(vec![("model", blob("model", model.to_msgpack())?)]))
}

/// Decode `vision.register_model` args.
pub fn decode_register_model(args: &Value) -> Result<ModelMetadata, VisionArgsError> {
    ModelMetadata::from_msgpack(binary(args, "model")?).map_err(|e| decode_err("model", e))
}

/// A decoded `vision.infer` request: the model to run and the frame to run it
/// on, named by the descriptor the engine published for it.
#[derive(Debug, Clone, PartialEq)]
pub struct InferRequest {
    pub model_id: String,
    pub frame: FrameDescriptor,
}

/// `vision.infer` args: `{model_id, descriptor}`. The pixels stay in the ring
/// the descriptor names.
pub fn infer_args(model_id: &str, frame: &FrameDescriptor) -> Result<Value, VisionArgsError> {
    Ok(map(vec![
        ("model_id", Value::from(model_id)),
        ("descriptor", blob("descriptor", frame.to_msgpack())?),
    ]))
}

/// Decode `vision.infer` args, rejecting a descriptor whose version this build
/// does not speak.
pub fn decode_infer(args: &Value) -> Result<InferRequest, VisionArgsError> {
    let model_id = field(args, "model_id")?
        .as_str()
        .ok_or_else(|| decode_err("model_id", "not a string"))?
        .to_string();
    let frame = FrameDescriptor::from_msgpack(binary(args, "descriptor")?)
        .map_err(|e| decode_err("descriptor", e))?;
    Ok(InferRequest { model_id, frame })
}

/// The `vision.infer` reply: `{batch}`, the model's detections on that frame.
pub fn infer_reply(batch: &DetectionBatch) -> Result<Value, VisionArgsError> {
    publish_detection_args(batch)
}

/// Decode the `vision.infer` reply.
pub fn decode_infer_reply(args: &Value) -> Result<DetectionBatch, VisionArgsError> {
    decode_publish_detection(args)
}

/// A decoded `vision.designate_track` request: the camera whose tracker locks,
/// and the box it locks onto.
#[derive(Debug, Clone, PartialEq)]
pub struct DesignateTrack {
    pub camera_id: String,
    pub target: Detection,
    /// The track the operator picked, when the request names one.
    pub track_id: Option<u64>,
    /// The box is the operator's subject seen again ([`CONTINUE_FIELD`]).
    pub continues: bool,
    /// The host says the calling plugin holds the motion lease
    /// ([`MOTION_LEASE_FIELD`]).
    pub motion_lease: bool,
}

/// `vision.designate_track` args from the detection to lock onto. Only its box,
/// label and confidence cross; the box is required.
pub fn designate_track_args(camera_id: &str, target: &Detection) -> Result<Value, VisionArgsError> {
    let bbox = target.bbox.ok_or(VisionArgsError::Missing("bbox"))?;
    Ok(map(vec![
        ("camera_id", Value::from(camera_id)),
        (
            "bbox",
            map(vec![
                ("x", Value::from(f64::from(bbox.x))),
                ("y", Value::from(f64::from(bbox.y))),
                ("width", Value::from(f64::from(bbox.width))),
                ("height", Value::from(f64::from(bbox.height))),
            ]),
        ),
        ("class_label", Value::from(target.class_label.as_str())),
        ("confidence", Value::from(f64::from(target.confidence))),
    ]))
}

/// [`designate_track_args`] asking the engine to continue the operator's
/// designation on this box ([`CONTINUE_FIELD`]).
pub fn continue_track_args(camera_id: &str, target: &Detection) -> Result<Value, VisionArgsError> {
    let args = designate_track_args(camera_id, target)?;
    Ok(stamped(&args, CONTINUE_FIELD, Value::Boolean(true)))
}

/// Decode `vision.designate_track` args. Box fields read with numeric coercion,
/// so an int- or float-encoded value decodes the same. Every box field is
/// required and must be finite, `x`/`y` non-negative and `width`/`height`
/// positive: a NaN or zero-size box would seed a tracker that never associates
/// or predicts NaN. `class_label` defaults to empty and `confidence` to full,
/// clamped to `0..=1`: the operator's pick overrides the auto-lock regardless.
/// `track_id` is `None` unless it is a non-negative integer; `continue` and
/// `motion_lease` are false unless they are `true`.
pub fn decode_designate_track(args: &Value) -> Result<DesignateTrack, VisionArgsError> {
    let camera_id = field(args, "camera_id")?
        .as_str()
        .ok_or_else(|| decode_err("camera_id", "not a string"))?
        .to_string();
    let bbox = field(args, "bbox")?;
    if !bbox.is_map() {
        return Err(decode_err("bbox", "not a map"));
    }
    let side = |k: &'static str| -> Result<f32, VisionArgsError> {
        let v = field(bbox, k)
            .ok()
            .and_then(number)
            .ok_or_else(|| decode_err("bbox", format!("`{k}` is missing or not a number")))?;
        if v.is_finite() {
            Ok(v)
        } else {
            Err(decode_err("bbox", format!("`{k}` is not finite")))
        }
    };
    let (x, y, width, height) = (side("x")?, side("y")?, side("width")?, side("height")?);
    if x < 0.0 || y < 0.0 {
        return Err(decode_err("bbox", "x and y must be non-negative"));
    }
    if width <= 0.0 || height <= 0.0 {
        return Err(decode_err("bbox", "width and height must be positive"));
    }
    let confidence = field(args, "confidence")
        .ok()
        .and_then(number)
        .filter(|c| c.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let target = Detection {
        bbox: Some(BoundingBox {
            x,
            y,
            width,
            height,
        }),
        class_label: field(args, "class_label")
            .ok()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        confidence,
        track_id: None,
        assoc_confidence: None,
        lock_state: None,
        attributes: None,
        mask: None,
        keypoints: None,
        depth: None,
        world_pos: None,
        track_state: None,
        appearance_id: None,
    };
    let flag = |key| field(args, key).ok().and_then(Value::as_bool) == Some(true);
    Ok(DesignateTrack {
        camera_id,
        target,
        track_id: field(args, "track_id").ok().and_then(Value::as_u64),
        continues: flag(CONTINUE_FIELD),
        motion_lease: flag(MOTION_LEASE_FIELD),
    })
}

fn map(pairs: Vec<(&str, Value)>) -> Value {
    Value::Map(
        pairs
            .into_iter()
            .map(|(k, v)| (Value::from(k), v))
            .collect(),
    )
}

fn blob(
    field: &'static str,
    encoded: Result<Vec<u8>, rmp_serde::encode::Error>,
) -> Result<Value, VisionArgsError> {
    encoded
        .map(Value::Binary)
        .map_err(|e| VisionArgsError::Encode {
            field,
            reason: e.to_string(),
        })
}

fn field<'a>(args: &'a Value, key: &'static str) -> Result<&'a Value, VisionArgsError> {
    let Value::Map(entries) = args else {
        return Err(VisionArgsError::NotAMap);
    };
    entries
        .iter()
        .find(|(k, _)| k.as_str() == Some(key))
        .map(|(_, v)| v)
        .ok_or(VisionArgsError::Missing(key))
}

fn binary<'a>(args: &'a Value, key: &'static str) -> Result<&'a [u8], VisionArgsError> {
    match field(args, key)? {
        Value::Binary(bytes) => Ok(bytes),
        _ => Err(decode_err(key, "not binary")),
    }
}

fn decode_err(field: &'static str, reason: impl ToString) -> VisionArgsError {
    VisionArgsError::Decode {
        field,
        reason: reason.to_string(),
    }
}

/// Any msgpack number as f32.
fn number(v: &Value) -> Option<f32> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|i| i as f64))
        .or_else(|| v.as_u64().map(|u| u as f64))
        .map(|f| f as f32)
}

#[cfg(test)]
mod tests;
