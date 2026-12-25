//! MAVLink v2 signing write routes: FC enrollment and store clear.
//!
//! These write routes let the GCS push a key to the FC and clear the FC's
//! signing store, each by building a MAVLink frame and writing it to
//! `/run/ados/mavlink.sock`, the same socket the router forwards to the FC. They
//! are the write companions to the [`crate::routes::signing`] reads. The node
//! keeps a key only when the operator lets it sign its own frames
//! (`agent_key`).
//!
//! ## What the frames are
//!
//! The frames are MAVLink v2 with the source identity `srcSystem=255,
//! srcComponent=190` (mission-planner component), and the router forwards the
//! frame with that header. A router that holds a signing key signs it, which is
//! what an FC already enforcing signing requires.
//!
//! - **`POST /api/mavlink/signing/enroll-fc`** parses the 64-hex-char body into a
//!   32-byte key and sends `SETUP_SIGNING` (the key + an initial timestamp in
//!   10-microsecond units since 2015-01-01 UTC) **twice, 200 ms apart**, so a
//!   single-frame radio hiccup during enrollment does not lose the key. The key
//!   buffer is overwritten with zeros before the route returns. The response is
//!   `{sent, verified, key_id, enrolled_at}`: `key_id` is the first 8 hex chars of
//!   sha256(key) (a fingerprint, never the key), `enrolled_at` an ISO-8601 UTC
//!   timestamp at seconds precision.
//! - **`POST /api/mavlink/signing/disable-on-fc`** sends `SETUP_SIGNING` with an
//!   all-zero key and a zero timestamp, which ArduPilot recognises as
//!   "disable signing", and returns `{sent, verified}`.
//!
//! ## Sent is not applied
//!
//! Writing the frame proves only that the router took it. An FC that already
//! enforces signing drops a `SETUP_SIGNING` that is unsigned, or signed with
//! another key, on every link but its USB channel, and says nothing. So each
//! route watches the FC's own frames for `VERIFY_WINDOW` after the send, on the
//! same socket connection: enrollment is `verified` once a frame from the
//! target arrives signed with the new key, and a disable once one from the
//! target arrives unsigned. `verified: false` means no such frame was seen, not
//! that the write failed, and the key the node holds stays in use.
//!
//! ## Error shapes (the wire shapes clients parse)
//!
//! Both gate on the FC being connected first (`503 {"detail":"FC not
//! connected"}` when not). A failure to reach the MAVLink socket is `503
//! {"detail":"MAVLink command link unavailable"}`. A bad body on enroll is
//! `400 {"detail": <parse error>}` (the exact `parse_key_hex` message). A node
//! that is to hold the key and cannot store it answers 500 before sending
//! anything. Any other send failure degrades to the route's
//! `500 {"detail": ...}` ("enrollment failed" / "disable failed"), never a panic.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use ados_protocol::mavlink::ardupilotmega::{MavMessage, SETUP_SIGNING_DATA};
use ados_protocol::mavlink::{self, MavHeader};
use ados_protocol::mavlink_signing::{Key, KEY_LEN};

use ados_control_core::ipc::{AckStream, FrameRead};
use ados_control_core::routes::detail;
use ados_control_core::state::AppState;

mod agent_key;
mod frames;

use frames::*;

/// How long a signing write watches the FC's frames for proof it applied.
const VERIFY_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

/// The source identity stamped on every signing frame
/// (`srcSystem=255, srcComponent=MAV_COMP_ID_MISSIONPLANNER`). The router
/// forwards the frame verbatim, so this header is on the wire.
const SOURCE_SYSTEM_ID: u8 = 255;
const SOURCE_COMPONENT_ID: u8 = 190;

/// Seconds from the POSIX epoch (1970-01-01 UTC) to 2015-01-01 UTC, the MAVLink
/// signing epoch the initial timestamp is measured from.
const EPOCH_2015_UNIX_SECONDS: i64 = 1_420_070_400;

/// 10-microsecond units per second: the `SETUP_SIGNING` `initial_timestamp` is in
/// 10-µs units, so seconds-since-2015 is scaled by this.
const TEN_US_PER_SECOND: f64 = 100_000.0;

/// Body for `POST /api/mavlink/signing/enroll-fc`. `key_hex` is the 32-byte key as
/// exactly 64 lowercase hex chars (NEVER logged); the three target/link fields fall
/// back to their documented defaults when omitted. The numeric fields are bounded in
/// the handler, so an out-of-range value is a 400, not a clamp.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct EnrollRequest {
    /// The 32-byte MAVLink signing key as 64 lowercase hex chars. Sensitive: never
    /// logged (hence no `Debug`), and the parsed bytes are zeroized on every path.
    pub key_hex: String,
    /// The signing link id. Carried in the response log only; not on the wire.
    #[serde(default)]
    pub link_id: i64,
    /// The target system id. Defaults to the resolved FC target.
    #[serde(default)]
    pub target_system: Option<i64>,
    /// The target component id. Defaults to the resolved FC target.
    #[serde(default)]
    pub target_component: Option<i64>,
    /// Let the node keep the key and sign its own frames. Omitted, a node that
    /// holds a key now holds the new one too, and any other holds none. Honoured
    /// only with `mavlink.agent_signing` on; the key is then stored at
    /// `<config dir>/mavlink-signing.key` (0600) for the router to load.
    #[serde(default)]
    pub agent_holds_key: Option<bool>,
}

/// `POST /api/mavlink/signing/enroll-fc` on success: the key went out twice.
/// `key_id` is the first 8 hex chars of sha256(key), never the key;
/// `enrolled_at` is ISO-8601 UTC at seconds precision.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct EnrollAnswer {
    pub sent: bool,
    /// A frame from the target signed with the new key was seen.
    pub verified: bool,
    pub key_id: String,
    pub enrolled_at: String,
    /// The node has the new key for its own frames, and signs with it once the
    /// FC does. False with a verified enrollment, it holds no key any more.
    pub agent_holds_key: bool,
}

/// `POST /api/mavlink/signing/disable-on-fc` on success: the clear went out.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DisableAnswer {
    pub sent: bool,
    /// An unsigned frame from the target was seen after the clear.
    pub verified: bool,
}

/// `POST /api/mavlink/signing/enroll-fc` → push a 32-byte signing key to the FC.
///
/// Gates on the FC being connected (`503` when not), parses+validates the hex key
/// (`400` with the exact parse error on a bad body), then builds `SETUP_SIGNING`
/// and writes it to the MAVLink socket twice. On success returns `{sent: true,
/// verified, key_id, enrolled_at}` — `verified` is whether a frame from the
/// target signed with this key was seen within `VERIFY_WINDOW`, `key_id` the
/// first 8 hex of sha256(key), never the key. A failure to reach the socket is
/// `503 "MAVLink command link unavailable"`; any other failure is
/// `500 "enrollment failed"`.
///
/// A node that is to hold the key stores it beside the one it signs with before
/// anything is sent, and drops the old one only when the new one is verified.
#[allow(clippy::result_large_err)]
pub async fn enroll_fc(
    State(state): State<AppState>,
    Json(req): Json<EnrollRequest>,
) -> Result<Json<EnrollAnswer>, Response> {
    if !state.fc_connected() {
        return Err(detail(StatusCode::SERVICE_UNAVAILABLE, "FC not connected"));
    }

    // Parse + validate the field bounds, then the
    // hex. A bad body is a 400 before any send.
    let fc = ados_control_core::fc_target::fc_target(&state);
    let target_system = match bounded_u8(req.target_system.unwrap_or(i64::from(fc.0)), 1, 255) {
        Ok(v) => v,
        Err(()) => {
            return Err(detail(
                StatusCode::BAD_REQUEST,
                "target_system out of range",
            ))
        }
    };
    let target_component = match bounded_u8(req.target_component.unwrap_or(i64::from(fc.1)), 0, 255)
    {
        Ok(v) => v,
        Err(()) => {
            return Err(detail(
                StatusCode::BAD_REQUEST,
                "target_component out of range",
            ))
        }
    };
    if !(0..=255).contains(&req.link_id) {
        return Err(detail(StatusCode::BAD_REQUEST, "link_id out of range"));
    }

    // A non-64-char or non-hex body is a 400 carrying the exact error message
    // clients show. The key is zeroized when it goes out of scope.
    let key = match parse_key_hex(&req.key_hex) {
        Ok(bytes) => bytes,
        Err(msg) => return Err(detail(StatusCode::BAD_REQUEST, msg)),
    };

    // Build the SETUP_SIGNING frame once (the same bytes are sent twice).
    let initial_ts = initial_timestamp_10us(OffsetDateTime::now_utc());
    let key_id = fingerprint(&key[..]);
    let frame =
        match build_setup_signing_frame(target_system, target_component, &key[..], initial_ts) {
            Ok(bytes) => bytes,
            Err(()) => {
                tracing::error!("signing enroll frame serialize failed");
                return Err(detail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "enrollment failed",
                ));
            }
        };

    // One connection carries the sends and the observation, so it sees only FC
    // frames broadcast after it connected.
    let mut stream = match state.mavlink.open_ack_stream().await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "signing enroll connect failed");
            return Err(detail(
                StatusCode::SERVICE_UNAVAILABLE,
                "MAVLink command link unavailable",
            ));
        }
    };

    let agent_holds_key = agent_key::wanted(&state, req.agent_holds_key);
    if agent_holds_key {
        if let Err(e) = agent_key::stage(&state, &key) {
            tracing::error!(error = %e, "signing enroll key store failed");
            return Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the node could not store the key; nothing was sent to the flight controller",
            ));
        }
    }

    // Send twice, 200 ms apart, for radio
    // resilience. A failure on the first frame is the link-unavailable 503.
    if let Err(e) = stream.write_frame(&frame).await {
        tracing::warn!(error = %e, "signing enroll send (1/2) failed");
        return Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "MAVLink command link unavailable",
        ));
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    if let Err(e) = stream.write_frame(&frame).await {
        // The FIRST frame already reached the FC, so the key may well be
        // enrolled and the FC may already be rejecting unsigned frames. A bare
        // 500 "enrollment failed" tells the operator the opposite and invites
        // them to walk away from an aircraft they can no longer command.
        // Report the ambiguity instead, and hand back the fingerprint so the
        // GCS can name the key the operator must keep.
        tracing::error!(error = %e, key_id = %key_id, "signing enroll send (2/2) failed after first frame was sent");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "detail": "enrollment may have partially applied: the first SETUP_SIGNING frame \
                           was sent but the confirming repeat failed. Treat the FC as possibly \
                           enrolled with this key — verify signing state before flying, and keep \
                           the key.",
                "partially_applied": true,
                "key_id": key_id,
            })),
        )
            .into_response());
    }

    let verified = observe(&mut stream, VERIFY_WINDOW, |f| {
        signed_by(f, target_system, &key)
    })
    .await;
    if verified {
        agent_key::settle(&state, agent_holds_key.then_some(&*key));
    }

    let enrolled_at = iso8601_seconds_utc(OffsetDateTime::now_utc());

    // Log the fingerprint only, never the key.
    tracing::info!(key_id = %key_id, link_id = req.link_id, target_system, verified, agent_holds_key, "signing enroll sent");
    Ok(Json(EnrollAnswer {
        sent: true,
        verified,
        key_id,
        enrolled_at,
        agent_holds_key,
    }))
}

/// The optional `POST .../disable-on-fc` body: the same target an enrolment names,
/// so an FC enrolled at a system id other than 1 is the one that gets cleared.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DisableRequest {
    #[serde(default)]
    pub target_system: Option<i64>,
    #[serde(default)]
    pub target_component: Option<i64>,
}

/// `POST /api/mavlink/signing/disable-on-fc` → clear the FC's signing store.
///
/// Takes an optional `{target_system, target_component}` body (defaulting to the
/// resolved FC target, with the same bounds enrolment uses). Gates on the FC
/// being connected
/// (`503` when not), then sends `SETUP_SIGNING` with an all-zero key + a zero
/// timestamp (ArduPilot reads this as "disable signing") and returns `{sent:
/// true, verified}`, `verified` being whether an unsigned frame from the target
/// was seen within `VERIFY_WINDOW`. An FC that enforces signing applies the
/// frame only from its USB channel, or signed by a router that holds its key;
/// otherwise it is dropped and `verified` stays false. The node's own key is
/// deleted only when `verified`. A socket failure is
/// `503 "MAVLink command link unavailable"`; any other failure is
/// `500 "disable failed"`.
#[allow(clippy::result_large_err)]
pub async fn disable_on_fc(
    State(state): State<AppState>,
    body: Option<Json<DisableRequest>>,
) -> Result<Json<DisableAnswer>, Response> {
    if !state.fc_connected() {
        return Err(detail(StatusCode::SERVICE_UNAVAILABLE, "FC not connected"));
    }
    let fc = ados_control_core::fc_target::fc_target(&state);
    let (target_system, target_component) = match disable_target(body.map(|Json(b)| b), fc) {
        Ok(t) => t,
        Err(msg) => return Err(detail(StatusCode::BAD_REQUEST, msg)),
    };

    let zero_key = [0u8; KEY_LEN];
    let frame = match build_setup_signing_frame(target_system, target_component, &zero_key, 0) {
        Ok(bytes) => bytes,
        Err(()) => {
            tracing::error!("signing disable frame serialize failed");
            return Err(detail(StatusCode::INTERNAL_SERVER_ERROR, "disable failed"));
        }
    };

    let mut stream = match state.mavlink.open_ack_stream().await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "signing disable connect failed");
            return Err(detail(
                StatusCode::SERVICE_UNAVAILABLE,
                "MAVLink command link unavailable",
            ));
        }
    };
    if let Err(e) = stream.write_frame(&frame).await {
        tracing::warn!(error = %e, "signing disable send failed");
        return Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "MAVLink command link unavailable",
        ));
    }
    let verified = observe(&mut stream, VERIFY_WINDOW, |f| {
        unsigned_from(f, target_system, target_component)
    })
    .await;
    if verified {
        agent_key::settle(&state, None);
    }
    tracing::info!(
        target_system,
        target_component,
        verified,
        "signing disable sent"
    );
    Ok(Json(DisableAnswer {
        sent: true,
        verified,
    }))
}

/// Read FC frames off `stream` until one satisfies `matches` or `window` closes.
/// A closed or stalled stream ends the watch unproven.
async fn observe(
    stream: &mut AckStream,
    window: std::time::Duration,
    mut matches: impl FnMut(&[u8]) -> bool,
) -> bool {
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        match stream.read_frame(deadline - now).await {
            FrameRead::Frame(f) if matches(&f) => return true,
            FrameRead::Frame(_) => {}
            FrameRead::Timeout | FrameRead::Eof => return false,
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
