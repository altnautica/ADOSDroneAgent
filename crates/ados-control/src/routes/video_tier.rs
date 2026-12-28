//! Drone-side video tier: **`GET`, `POST` and `DELETE /api/video/tier`**.
//!
//! ```text
//! POST   {"tier":"grid"}                               plain set: moves the base
//! POST   {"tier":"main","holder":"<id>","ttl_s":N}     create / renew a lease
//! POST   {..., "radio":true}                           a lease on the radio's part
//! DELETE ?holder=<id>                                  release (unknown holder: 200)
//! GET                                                  current state
//! ```
//!
//! The tiers are `thumb` (320x180, 1 fps, 50 kbps), `low` (640x360, 10 fps,
//! 600 kbps), `grid` (848x480, 15 fps, 800 kbps) and `main` (the operator's
//! `video.camera` settings, 1280x720, 30 fps, 4000 kbps by default).
//!
//! The effective tier is the highest live lease, else the base: the boot tier,
//! or the last plain set (which is what a ground station sends). A lease lapses
//! `ttl_s` seconds after its last renewal, so a viewer that goes away cannot
//! leave a drone on `main`. `holder` is 1-64 characters of `[A-Za-z0-9._:-]`
//! (`vision` is reserved for the on-board vision tap's own lease); `ttl_s` is an
//! integer from 5 to 120 and defaults to 30. Anything else is a `400`.
//!
//! A lease with `radio` set is a claim on what the long-range radio carries,
//! which on a ground station's hotspot is its own matter: the picture goes over
//! Wi-Fi, and the radio carries `thumb` unless a lease asks for more. The ground
//! station sends it, under a holder of its own.
//!
//! Every method answers `200` with the state the encoder ACTUALLY applied, not
//! the one that was asked for:
//!
//! ```text
//! {"tier":"main","base_tier":"grid","dual":true,"width":1280,"height":720,
//!  "fps":30,"bitrate_kbps":4000,"ceiling_kbps":null,"ceiling_deferred":false,
//!  "encoder_respawns":0,
//!  "radio_tier":"thumb",
//!  "leases":[{"holder":"gcs-1","radio":false,"tier":"main","expires_in_s":29.9}]}
//! ```
//!
//! `dual` is a fact of the drone's camera configuration: `main` is always
//! encoded on the media path `main`, and the tier moves a second encode on the
//! media path `grid`. Without it there is one encode, on `main`, at the tier.
//!
//! This route is a thin REST surface over `ados-video`'s encoder command socket
//! — the one entry point both this route and the adaptive-bitrate ladder in
//! `ados-radio` drive, so a tier change, a lease and a link-quality clamp
//! compose instead of clobbering one another. `ados-video` owns the encoder and
//! the lease expiry; this front only asks. A rig with no video pipeline (the
//! socket is absent, or the service is down) answers `503` rather than
//! pretending the request took. A ground station answers `404
//! E_PROFILE_MISMATCH` on every method.

use std::collections::HashMap;
use std::fmt::Display;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::Serialize;
use serde_json::Value;

use ados_link_model::encoder::{check_lease_holder, lease_seconds_in_range, LEASE_DEFAULT_S};
use ados_link_model::encoder::{EncoderState, VideoTier};

use ados_control_core::routes::detail;
use ados_control_core::state::AppState;

/// A validated `POST /api/video/tier` body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TierRequest {
    /// No holder: move the base tier.
    Set(VideoTier),
    /// Create or renew that holder's lease.
    Lease {
        holder: String,
        tier: VideoTier,
        ttl_s: u64,
        radio: bool,
    },
}

/// The applied encoder state, as `GET`, `POST` and `DELETE
/// /api/video/tier` report it. Fields in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoTierState {
    /// What the drone runs with no lease live.
    pub base_tier: VideoTier,
    pub bitrate_kbps: u32,
    /// True when the adaptive clamp was accepted but deliberately not pushed to
    /// the encoder (too small to be worth a respawn); `bitrate_kbps` is then
    /// the rate the encoder really runs.
    pub ceiling_deferred: bool,
    /// The adaptive ladder's clamp; `null` when unclamped.
    pub ceiling_kbps: Option<u32>,
    /// Two encodes run side by side: `main` always, and the tier moves the
    /// second output. Set by the camera configuration, so it does not change
    /// while an encoder starts, restarts or has lost its camera.
    pub dual: bool,
    /// Respawns of the `main` output's encoder alone since the video service
    /// started.
    pub encoder_respawns: u64,
    pub fps: u32,
    pub height: u32,
    /// The live leases.
    pub leases: Vec<VideoTierLease>,
    /// What the long-range radio carries: `thumb` too when only a keyframe every
    /// other second of a larger stream is sent. `null` on a drone that sends no
    /// video over the radio.
    pub radio_tier: Option<VideoTier>,
    /// The effective tier: the highest live lease, else the base, and never
    /// below what an attached vision engine needs.
    pub tier: VideoTier,
    pub width: u32,
}

/// One live lease. Fields in sorted wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoTierLease {
    /// Seconds until the lease ends; `null` for the vision tap's lease, which
    /// has no expiry.
    pub expires_in_s: Option<f64>,
    pub holder: String,
    /// The claim is on what the long-range radio carries.
    pub radio: bool,
    pub tier: VideoTier,
}

/// `GET /api/video/tier` — this drone's current state.
#[allow(clippy::result_large_err)]
pub async fn get_video_tier(
    State(state): State<AppState>,
) -> Result<Json<VideoTierState>, Response> {
    if ados_control_core::routes::gate::is_ground_station(&state) {
        return Err(ados_control_core::routes::error::profile_mismatch());
    }
    respond(
        ados_link_model::encoder::state().await,
        "video pipeline state is unavailable",
    )
}

/// `POST /api/video/tier` — set the base tier, or create or renew a lease.
#[allow(clippy::result_large_err)]
pub async fn post_video_tier(
    State(state): State<AppState>,
    body: Option<Json<Value>>,
) -> Result<Json<VideoTierState>, Response> {
    // A ground station has no air-side encoder to retarget; the same
    // profile-mismatch shape every profile-gated route uses.
    if ados_control_core::routes::gate::is_ground_station(&state) {
        return Err(ados_control_core::routes::error::profile_mismatch());
    }

    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let request = match parse_post(&body) {
        Ok(request) => request,
        Err(message) => return Err(detail(StatusCode::BAD_REQUEST, message)),
    };
    let result = match &request {
        TierRequest::Set(tier) => ados_link_model::encoder::set_tier(*tier).await,
        TierRequest::Lease {
            holder,
            tier,
            ttl_s,
            radio,
        } => ados_link_model::encoder::set_lease(holder, *tier, *ttl_s, *radio).await,
    };
    if let Err(e) = &result {
        tracing::warn!(error = %e, request = ?request, "video_tier_set_failed");
    }
    respond(result, "video pipeline did not accept the tier change")
}

/// `DELETE /api/video/tier?holder=<id>` — release that holder's lease.
/// Idempotent: a holder that holds nothing still answers `200`.
#[allow(clippy::result_large_err)]
pub async fn delete_video_tier(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<VideoTierState>, Response> {
    if ados_control_core::routes::gate::is_ground_station(&state) {
        return Err(ados_control_core::routes::error::profile_mismatch());
    }
    let holder = match parse_release_query(&query) {
        Ok(holder) => holder,
        Err(message) => return Err(detail(StatusCode::BAD_REQUEST, message)),
    };
    let result = ados_link_model::encoder::release_lease(&holder).await;
    if let Err(e) = &result {
        tracing::warn!(error = %e, holder = %holder, "video_tier_release_failed");
    }
    respond(result, "video pipeline did not accept the lease release")
}

/// Validate a `POST` body. The error is the `400` detail.
pub(crate) fn parse_post(body: &Value) -> Result<TierRequest, String> {
    let Some(tier) = body
        .get("tier")
        .and_then(Value::as_str)
        .and_then(VideoTier::parse)
    else {
        return Err("tier must be one of thumb, low, grid, main".to_string());
    };
    match body.get("holder") {
        None | Some(Value::Null) => Ok(TierRequest::Set(tier)),
        Some(raw) => Ok(TierRequest::Lease {
            holder: parse_holder(raw.as_str())?,
            tier,
            ttl_s: parse_ttl_s(body.get("ttl_s"))?,
            radio: parse_radio(body.get("radio"))?,
        }),
    }
}

/// `ttl_s`: absent or `null` is the default, else an integer in range.
fn parse_ttl_s(raw: Option<&Value>) -> Result<u64, String> {
    match raw {
        None | Some(Value::Null) => Ok(LEASE_DEFAULT_S),
        Some(v) => match v.as_u64() {
            Some(n) if lease_seconds_in_range(n) => Ok(n),
            _ => Err("ttl_s must be an integer from 5 to 120".to_string()),
        },
    }
}

/// `radio`: absent or `null` is false.
fn parse_radio(raw: Option<&Value>) -> Result<bool, String> {
    match raw {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or("radio must be true or false".to_string()),
    }
}

/// Validate a `DELETE` query: the `holder` to release. The error is the `400`
/// detail.
pub(crate) fn parse_release_query(query: &HashMap<String, String>) -> Result<String, String> {
    parse_holder(query.get("holder").map(String::as_str))
}

fn parse_holder(raw: Option<&str>) -> Result<String, String> {
    let holder = raw.unwrap_or("");
    check_lease_holder(holder).map_err(str::to_string)?;
    Ok(holder.to_string())
}

/// `200` with the applied state, or `503` when the video service did not answer.
#[allow(clippy::result_large_err)]
fn respond<E: Display>(
    result: Result<EncoderState, E>,
    unavailable: &str,
) -> Result<Json<VideoTierState>, Response> {
    match result {
        Ok(applied) => Ok(Json(applied_body(&applied))),
        Err(e) => Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{unavailable}: {e}"),
        )),
    }
}

/// The applied encoder state, as the route reports it.
pub(crate) fn applied_body(applied: &EncoderState) -> VideoTierState {
    VideoTierState {
        base_tier: applied.base_tier,
        bitrate_kbps: applied.bitrate_kbps,
        ceiling_deferred: applied.ceiling_deferred,
        ceiling_kbps: applied.ceiling_kbps,
        dual: applied.dual,
        encoder_respawns: applied.encoder_respawns,
        fps: applied.fps,
        height: applied.height,
        leases: applied
            .leases
            .iter()
            .map(|l| VideoTierLease {
                expires_in_s: l.expires_in_s,
                holder: l.holder.clone(),
                radio: l.radio,
                tier: l.tier,
            })
            .collect(),
        radio_tier: applied.radio_tier,
        tier: applied.tier,
        width: applied.width,
    }
}

#[cfg(test)]
#[path = "video_tier_tests.rs"]
mod tests;
