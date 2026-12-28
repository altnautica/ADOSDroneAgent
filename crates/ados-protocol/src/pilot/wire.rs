//! Framing and op-keyed (de)serialisation for `pilot.v1`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{ActionReq, Goal, Holder, Input, Request, ViewDemand, PILOT_MAX_FRAME};
use crate::frame::encode_frame;

mod surface;
use surface::{sid_of, target_of};
pub use surface::{
    surface_sid, DELIVERY_UNKNOWN, SID_MAX_LEN, SURFACE_OPS, TARGET_MISMATCH, TARGET_OUTDATED,
    TARGET_REQUIRED, TARGET_UNKNOWN, TARGET_UNREACHABLE,
};

/// Why a `pilot.v1` message could not be read or decoded.
#[derive(Debug, thiserror::Error)]
pub enum PilotWireError {
    #[error("pilot frame: {0}")]
    Frame(#[from] crate::frame::FrameError),
    #[error("pilot io: {0}")]
    Io(#[from] std::io::Error),
    #[error("pilot message is not a msgpack map with a string `op`")]
    NoOp,
    #[error("pilot message `{op}` is malformed: {err}")]
    Malformed { op: String, err: String },
    #[error("pilot message encode: {0}")]
    Encode(String),
}

/// Read one length-prefixed body. `Ok(None)` on a clean EOF before a header.
pub async fn read_msg<R: AsyncReadExt + Unpin>(
    r: &mut R,
) -> Result<Option<Vec<u8>>, PilotWireError> {
    Ok(crate::ipc::read_length_prefixed(r, PILOT_MAX_FRAME, true).await?)
}

/// Write one body with its length prefix.
pub async fn write_msg<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    body: &[u8],
) -> Result<(), PilotWireError> {
    let framed = encode_frame(body, PILOT_MAX_FRAME)?;
    w.write_all(&framed).await?;
    Ok(())
}

/// Encode `body` (a struct or map) as a msgpack map with `op` added first.
pub fn encode_op<T: Serialize + ?Sized>(op: &str, body: &T) -> Result<Vec<u8>, PilotWireError> {
    let named = rmp_serde::to_vec_named(body).map_err(|e| PilotWireError::Encode(e.to_string()))?;
    let value = rmpv::decode::read_value(&mut named.as_slice())
        .map_err(|e| PilotWireError::Encode(e.to_string()))?;
    let mut entries = vec![(rmpv::Value::from("op"), rmpv::Value::from(op))];
    match value {
        rmpv::Value::Map(m) => {
            entries.extend(m.into_iter().filter(|(k, _)| k.as_str() != Some("op")))
        }
        rmpv::Value::Nil => {}
        other => {
            return Err(PilotWireError::Encode(format!(
                "body is not a map: {other}"
            )))
        }
    }
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, &rmpv::Value::Map(entries))
        .map_err(|e| PilotWireError::Encode(e.to_string()))?;
    Ok(out)
}

/// A client message with what its envelope says about who sent it and which
/// drone it is for.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientFrame {
    pub request: Request,
    /// The surface instance id ([`surface_sid`]).
    pub sid: Option<String>,
    /// The drone it is for, by its device id.
    pub target_device: Option<String>,
}

/// The `op` of a msgpack body, and the decoded map.
pub fn peek_op(body: &[u8]) -> Result<(String, rmpv::Value), PilotWireError> {
    let value = rmpv::decode::read_value(&mut &body[..]).map_err(|_| PilotWireError::NoOp)?;
    let op = match &value {
        rmpv::Value::Map(m) => m
            .iter()
            .find(|(k, _)| k.as_str() == Some("op"))
            .and_then(|(_, v)| v.as_str())
            .map(str::to_owned),
        _ => None,
    };
    op.map(|op| (op, value)).ok_or(PilotWireError::NoOp)
}

fn field<T: DeserializeOwned>(op: &str, value: rmpv::Value) -> Result<T, PilotWireError> {
    let malformed = |err: String| PilotWireError::Malformed {
        op: op.to_owned(),
        err,
    };
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &value).map_err(|e| malformed(e.to_string()))?;
    rmp_serde::from_slice(&bytes).map_err(|e| malformed(e.to_string()))
}

#[derive(Deserialize)]
struct SrcSession {
    src: String,
    session: u32,
}
#[derive(Deserialize)]
struct Src {
    #[serde(default)]
    src: String,
}
#[derive(Deserialize)]
struct LeaseAcq {
    holder: Holder,
    #[serde(default = "motion")]
    kind: String,
    #[serde(default)]
    activated_ms: Option<u64>,
}
fn motion() -> String {
    "motion".to_owned()
}
#[derive(Deserialize)]
struct LeaseRel {
    lease_id: u64,
}
#[derive(Deserialize)]
struct GoalReq {
    lease_id: u64,
    goal: Goal,
}
#[derive(Serialize, Deserialize)]
struct GotoReq {
    n: f32,
    e: f32,
    d: f32,
    #[serde(default)]
    yaw: Option<f32>,
}
#[derive(Serialize, Deserialize)]
struct SwarmReq {
    vn: f32,
    ve: f32,
    vd: f32,
    #[serde(default)]
    yaw: Option<f32>,
}
#[derive(Deserialize)]
struct FeedReq {
    topic: String,
    payload: rmpv::Value,
}

/// Decode a client request body.
pub fn decode_request(body: &[u8]) -> Result<Request, PilotWireError> {
    decode_client(body).map(|f| f.request)
}

/// Decode a client request body with its envelope.
pub fn decode_client(body: &[u8]) -> Result<ClientFrame, PilotWireError> {
    let (op, value) = peek_op(body)?;
    let target_device = target_of(&op, &value)?;
    let sid = sid_of(&value);
    let request = match op.as_str() {
        "input" => Request::Input(field::<Input>(&op, value)?),
        "release" => {
            let s: SrcSession = field(&op, value)?;
            Request::Release {
                src: s.src,
                session: s.session,
            }
        }
        "session.take" => {
            let s: SrcSession = field(&op, value)?;
            Request::SessionTake {
                src: s.src,
                session: s.session,
            }
        }
        "hb" => Request::Hb {
            src: field::<Src>(&op, value)?.src,
        },
        "bye" => Request::Bye {
            src: field::<Src>(&op, value)?.src,
        },
        "action" => Request::Action(field::<ActionReq>(&op, value)?),
        "lease.acquire" => {
            let l: LeaseAcq = field(&op, value)?;
            Request::LeaseAcquire {
                holder: l.holder,
                kind: l.kind,
                activated_ms: l.activated_ms,
            }
        }
        "lease.release" => Request::LeaseRelease {
            lease_id: field::<LeaseRel>(&op, value)?.lease_id,
        },
        "goal" => {
            let g: GoalReq = field(&op, value)?;
            Request::Goal {
                lease_id: g.lease_id,
                goal: g.goal,
            }
        }
        "goto" => {
            let g: GotoReq = field(&op, value)?;
            Request::Goto {
                n: g.n,
                e: g.e,
                d: g.d,
                yaw: g.yaw,
            }
        }
        "subscribe" => Request::Subscribe,
        super::SWARM_GOAL_OP => {
            let g: SwarmReq = field(&op, value)?;
            Request::SwarmGoal {
                vn: g.vn,
                ve: g.ve,
                vd: g.vd,
                yaw: g.yaw,
            }
        }
        "view_demand" => Request::ViewDemand(field::<ViewDemand>(&op, value)?),
        "feed" => {
            let f: FeedReq = field(&op, value)?;
            Request::Feed {
                topic: f.topic,
                payload: f.payload,
            }
        }
        _ => Request::Other { op, body: value },
    };
    Ok(ClientFrame {
        request,
        sid,
        target_device,
    })
}

/// Encode a client request as the `pilot.v1` body [`decode_request`] reads
/// back to the same request.
pub fn encode_request(req: &Request) -> Result<Vec<u8>, PilotWireError> {
    #[derive(Serialize)]
    struct SrcSessionRef<'a> {
        src: &'a str,
        session: u32,
    }
    #[derive(Serialize)]
    struct SrcRef<'a> {
        src: &'a str,
    }
    #[derive(Serialize)]
    struct LeaseAcqRef<'a> {
        holder: &'a Holder,
        kind: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        activated_ms: Option<u64>,
    }
    #[derive(Serialize)]
    struct LeaseRelRef {
        lease_id: u64,
    }
    #[derive(Serialize)]
    struct GoalRef<'a> {
        lease_id: u64,
        goal: &'a Goal,
    }
    #[derive(Serialize)]
    struct FeedRef<'a> {
        topic: &'a str,
        payload: &'a rmpv::Value,
    }
    match req {
        Request::Input(i) => encode_op("input", i),
        Request::Release { src, session } => encode_op(
            "release",
            &SrcSessionRef {
                src,
                session: *session,
            },
        ),
        Request::SessionTake { src, session } => encode_op(
            "session.take",
            &SrcSessionRef {
                src,
                session: *session,
            },
        ),
        Request::Hb { src } => encode_op("hb", &SrcRef { src }),
        Request::Bye { src } => encode_op("bye", &SrcRef { src }),
        Request::Action(a) => encode_op("action", a),
        Request::LeaseAcquire {
            holder,
            kind,
            activated_ms,
        } => encode_op(
            "lease.acquire",
            &LeaseAcqRef {
                holder,
                kind,
                activated_ms: *activated_ms,
            },
        ),
        Request::LeaseRelease { lease_id } => encode_op(
            "lease.release",
            &LeaseRelRef {
                lease_id: *lease_id,
            },
        ),
        Request::Goal { lease_id, goal } => encode_op(
            "goal",
            &GoalRef {
                lease_id: *lease_id,
                goal,
            },
        ),
        &Request::Goto { n, e, d, yaw } => encode_op("goto", &GotoReq { n, e, d, yaw }),
        &Request::SwarmGoal { vn, ve, vd, yaw } => {
            encode_op(super::SWARM_GOAL_OP, &SwarmReq { vn, ve, vd, yaw })
        }
        Request::Subscribe => encode_op("subscribe", &()),
        Request::ViewDemand(v) => encode_op("view_demand", v),
        Request::Feed { topic, payload } => encode_op("feed", &FeedRef { topic, payload }),
        Request::Other { op, body } => encode_op(op, body),
    }
}

/// Re-encode a JSON client frame (as a surface sends it over the pilot
/// WebSocket) as a `pilot.v1` msgpack body, after checking it decodes.
pub fn json_to_request_body(
    frame: &serde_json::Value,
) -> Result<(Request, Vec<u8>), PilotWireError> {
    let body = rmp_serde::to_vec_named(frame).map_err(|e| PilotWireError::Encode(e.to_string()))?;
    let req = decode_request(&body)?;
    Ok((req, body))
}

/// Reply to `lease.acquire`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaseReply {
    pub ok: bool,
    #[serde(default)]
    pub lease_id: Option<u64>,
    #[serde(default)]
    pub err: Option<String>,
    #[serde(default)]
    pub holder: Option<Holder>,
}

/// Reply to `action`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionResult {
    pub name: String,
    #[serde(default)]
    pub id: Option<String>,
    pub ok: bool,
    #[serde(default)]
    pub err: Option<String>,
}

/// The `sticks` message sent to subscribers while a skill owns motion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sticks {
    pub lease_id: u64,
    pub axes: [f32; 4],
}

/// The `lease.revoked` message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaseRevoked {
    pub lease_id: u64,
    pub reason: String,
}

/// Progress toward a `vantage` goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum VantageState {
    /// Flying to the vantage point.
    Enroute,
    /// Within 1 m of the vantage point and nearly still.
    Arrived,
    /// No reachable point inside the search bound sees the area.
    NoVantage,
}

/// The `goal.status` message, published at every replan while the lease
/// goal is a `vantage` goal. The plugin host forwards it to the holder only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoalStatus {
    pub lease_id: u64,
    pub state: VantageState,
    #[serde(default)]
    pub vantage_ne: Option<[f32; 2]>,
    /// Fraction of the sample points in line of sight from the vantage point (0..1).
    pub coverage: f32,
    #[serde(default)]
    pub occluder_ne: Option<[f32; 2]>,
    #[serde(default)]
    pub occluder_width_m: Option<f32>,
}

impl GoalStatus {
    /// A status with no vantage point and no occluder; set them on the
    /// returned value.
    pub fn new(lease_id: u64, state: VantageState, coverage: f32) -> Self {
        Self {
            lease_id,
            state,
            vantage_ne: None,
            coverage,
            occluder_ne: None,
            occluder_width_m: None,
        }
    }
}

#[cfg(test)]
mod sid_tests;
#[cfg(test)]
mod target_tests;
#[cfg(test)]
mod tests;
