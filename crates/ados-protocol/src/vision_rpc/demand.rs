//! `vision.request_detection`: the lease that keeps the engine's detector,
//! depth model or landing surfaces running on one camera, and its reply.

use rmpv::Value;

use super::{decode_err, field, map, owner_of, VisionArgsError};

/// The longest lease one `vision.request_detection` may take.
pub const MAX_DETECTION_HOLD_MS: u64 = 60_000;

/// What a `vision.request_detection` lease keeps running on its camera. The
/// three kinds share one lease map in the engine, keyed by kind, camera and
/// owner. An absent `kind` is [`DemandKind::Detection`], the request's
/// original meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DemandKind {
    /// The object detector.
    #[default]
    Detection,
    /// The monocular depth model and its per-camera depth grid.
    Depth,
    /// The landing-zone candidates, computed from the depth grid (a surfaces
    /// lease runs the depth model too, without publishing its grid).
    Surfaces,
}

impl DemandKind {
    /// Every kind, in wire order.
    pub const ALL: [DemandKind; 3] = [
        DemandKind::Detection,
        DemandKind::Depth,
        DemandKind::Surfaces,
    ];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            DemandKind::Detection => "detection",
            DemandKind::Depth => "depth",
            DemandKind::Surfaces => "surfaces",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "detection" => Some(DemandKind::Detection),
            "depth" => Some(DemandKind::Depth),
            "surfaces" => Some(DemandKind::Surfaces),
            _ => None,
        }
    }
}

/// A decoded `vision.request_detection` request: keep `kind` running on
/// `camera_id` for `hold_ms` more milliseconds on behalf of `owner`, or, with
/// `hold_ms == 0`, release that owner's lease of that kind on the camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestDetection {
    pub kind: DemandKind,
    pub camera_id: String,
    pub hold_ms: u64,
    pub owner: String,
}

/// `vision.request_detection` args for a detection lease, without the owner
/// (the plugin host stamps it; a control-plane caller adds it with
/// [`with_owner`](super::with_owner)).
pub fn request_detection_args(camera_id: &str, hold_ms: u64) -> Value {
    request_demand_args(DemandKind::Detection, camera_id, hold_ms)
}

/// `vision.request_detection` args for a lease of `kind`, without the owner.
/// A detection lease carries no `kind`, so an engine that predates the field
/// reads it unchanged.
pub fn request_demand_args(kind: DemandKind, camera_id: &str, hold_ms: u64) -> Value {
    let mut pairs = vec![
        ("camera_id", Value::from(camera_id)),
        ("hold_ms", Value::from(hold_ms)),
    ];
    if kind != DemandKind::Detection {
        pairs.push(("kind", Value::from(kind.as_str())));
    }
    map(pairs)
}

/// Decode `vision.request_detection` args. `camera_id` and `owner` must be
/// non-empty; `hold_ms` is a whole number of milliseconds up to
/// [`MAX_DETECTION_HOLD_MS`] (an integral float decodes too); `kind`, when
/// present, is `detection`, `depth` or `surfaces`.
pub fn decode_request_detection(args: &Value) -> Result<RequestDetection, VisionArgsError> {
    let camera_id = field(args, "camera_id")?
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| decode_err("camera_id", "not a non-empty string"))?
        .to_string();
    let raw = field(args, "hold_ms")?;
    let hold_ms = raw
        .as_u64()
        .or_else(|| {
            raw.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0 && f.fract() == 0.0)
                .map(|f| f as u64)
        })
        .ok_or_else(|| decode_err("hold_ms", "not a non-negative whole number"))?;
    if hold_ms > MAX_DETECTION_HOLD_MS {
        return Err(decode_err(
            "hold_ms",
            format!("{hold_ms} exceeds the {MAX_DETECTION_HOLD_MS} ms maximum"),
        ));
    }
    let kind = decode_kind(args)?;
    let owner = owner_of(args)?.to_string();
    Ok(RequestDetection {
        kind,
        camera_id,
        hold_ms,
        owner,
    })
}

/// The optional `kind` field: absent or nil is detection.
fn decode_kind(args: &Value) -> Result<DemandKind, VisionArgsError> {
    match field(args, "kind") {
        Ok(Value::Nil) | Err(VisionArgsError::Missing(_)) => Ok(DemandKind::Detection),
        Ok(v) => v
            .as_str()
            .and_then(DemandKind::parse)
            .ok_or_else(|| decode_err("kind", "not one of detection, depth, surfaces")),
        Err(e) => Err(e),
    }
}

/// The `vision.request_detection` reply: whether `kind` now runs on the
/// camera and, while a lease holds it on, when the last lease of that kind
/// ends (the engine's monotonic clock, milliseconds). `detecting` keeps its
/// name for every kind: it means "running".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionDemandReply {
    pub kind: DemandKind,
    pub camera_id: String,
    pub detecting: bool,
    pub until_ms: Option<u64>,
}

/// Encode the `vision.request_detection` reply.
pub fn request_detection_reply(reply: &DetectionDemandReply) -> Value {
    map(vec![
        ("kind", Value::from(reply.kind.as_str())),
        ("camera_id", Value::from(reply.camera_id.as_str())),
        ("detecting", Value::Boolean(reply.detecting)),
        (
            "until_ms",
            reply.until_ms.map(Value::from).unwrap_or(Value::Nil),
        ),
    ])
}

/// Decode the `vision.request_detection` reply. A reply without `kind` (an
/// engine that predates it) is a detection reply.
pub fn decode_request_detection_reply(
    args: &Value,
) -> Result<DetectionDemandReply, VisionArgsError> {
    let camera_id = field(args, "camera_id")?
        .as_str()
        .ok_or_else(|| decode_err("camera_id", "not a string"))?
        .to_string();
    let detecting = field(args, "detecting")?
        .as_bool()
        .ok_or_else(|| decode_err("detecting", "not a bool"))?;
    let until_ms = match field(args, "until_ms") {
        Ok(Value::Nil) | Err(VisionArgsError::Missing(_)) => None,
        Ok(v) => Some(
            v.as_u64()
                .ok_or_else(|| decode_err("until_ms", "not an unsigned integer"))?,
        ),
        Err(e) => return Err(e),
    };
    Ok(DetectionDemandReply {
        kind: decode_kind(args)?,
        camera_id,
        detecting,
        until_ms,
    })
}
