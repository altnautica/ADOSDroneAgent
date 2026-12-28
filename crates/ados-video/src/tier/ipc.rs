//! The encoder command socket server — the ONE cross-process entry point for
//! changing what the encoder produces. Its client is
//! [`ados_link_model::encoder`].
//!
//! `ados-video` owns the encoder, but the controllers that steer it live in
//! other processes: `ados-control` serves `/api/video/tier` (the ground
//! station's assignment and a viewer's lease) and `ados-radio`'s
//! adaptive-bitrate ladder applies a clamp. All of them dial this socket rather
//! than each inventing a transport, so the composition rules in
//! [`super::resolve`] and [`super::lease`] are enforced in exactly one place.
//!
//! Newline-delimited JSON, one request object and one reply object per
//! connection — the same shape as the supervisor's `/run/ados/video-cmd.sock`.
//!
//! ```text
//! {"op":"video.encoder.tier.set","tier":"grid"}            // moves the base
//! {"op":"video.encoder.lease.set","holder":"gcs-1","tier":"main","ttl_s":30}
//! {"op":"video.encoder.lease.set","holder":"gs","tier":"thumb","ttl_s":120,"radio":true}
//! {"op":"video.encoder.lease.release","holder":"gcs-1"}     // unknown holder ok
//! {"op":"video.encoder.ceiling.set","bitrate_kbps":1200}   // null / absent clears
//! {"op":"video.encoder.get"}
//!
//! -> {"ok":true,"tier":"main","base_tier":"grid","dual":false,"ceiling_kbps":1200,
//!     "width":1280,"height":720,"fps":30,"bitrate_kbps":1200,
//!     "ceiling_deferred":false,"encoder_respawns":3,"radio_tier":"thumb",
//!     "leases":[{"holder":"gcs-1","radio":false,"tier":"main","expires_in_s":29.8},
//!               {"holder":"vision","radio":false,"tier":"low","expires_in_s":null}],
//!     "restarted":true,"applied":true}
//! -> {"ok":false,"error":"E_ARGS","detail":"…"}
//! ```
//!
//! `tier` is the effective tier: the highest live lease, else `base_tier`, and
//! never below the `vision` lease, which is a floor and lowers nothing. A
//! lease with `radio` set is on what the long-range radio carries; `radio_tier`
//! is what it does carry, `null` on a drone that sends no video over one. A
//! lease's `holder` is 1-64 characters of `[A-Za-z0-9._:-]`
//! (`vision` is reserved for the internal vision-tap lease, which has no
//! expiry) and `ttl_s` is an integer in `5..=120`. `leases` is read live at
//! reply time.
//!
//! `applied` is observed, never assumed: a set waits for the orchestrator to
//! actually apply it before answering, and reports `false` if the
//! acknowledgement did not arrive within [`APPLY_TIMEOUT`].
//!
//! The read path is deliberately NOT the socket: [`ados_link_model::encoder::read_state`] reads the
//! sidecar `ados-video` stamps on every apply, so a 1 Hz poller (the adaptive
//! ladder's self-heal check) and a 10 Hz poller (the state-snapshot builder that
//! feeds the swarm beacon's full-video bit) cost a tmpfs read, not a connection.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ados_link_model::encoder::{
    check_lease_holder, lease_seconds_in_range, EncoderState, VideoTier, APPLY_TIMEOUT,
};
use ados_protocol::commands::{self, CommandError, EncoderCommand};
#[cfg(unix)]
use ados_protocol::ipc::bind_command_socket;
#[cfg(unix)]
use ados_protocol::ipc::supervise::serve_supervised;
#[cfg(unix)]
use ados_protocol::local_socket::UnixStream;
use serde_json::{json, Value};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::EncoderControl;

/// Serve the encoder command socket until `shutdown` fires.
///
/// A failed bind is retried and a broken listener is bound again
/// ([`serve_supervised`]). Video never waits on it: a rig whose run dir is not
/// writable yet still streams, and becomes retargetable once the bind lands.
#[cfg(unix)]
pub async fn serve(
    control: Arc<EncoderControl>,
    path: &Path,
    shutdown: ados_protocol::shutdown::Shutdown,
) {
    serve_supervised(
        "video-encoder",
        || bind_command_socket(path, 0o660),
        |stream| {
            tokio::spawn(handle_conn(stream, Arc::clone(&control)));
        },
        shutdown,
    )
    .await;
    let _ = std::fs::remove_file(path);
}

/// Non-unix twin of [`serve`]: the command socket is a unix socket, so it is
/// never bound; the call parks until `shutdown` fires.
#[cfg(not(unix))]
pub async fn serve(
    _control: Arc<EncoderControl>,
    path: &Path,
    shutdown: ados_protocol::shutdown::Shutdown,
) {
    tracing::warn!(
        path = %path.display(),
        "video-encoder command socket not served: unix sockets are unavailable on this platform"
    );
    shutdown.wait().await;
}

#[cfg(unix)]
async fn handle_conn(stream: UnixStream, control: Arc<EncoderControl>) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).await.is_err() || line.trim().is_empty() {
        return;
    }
    let reply = dispatch(line.as_bytes(), &control).await;
    let mut body = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    body.push(b'\n');
    let _ = reader.get_mut().write_all(&body).await;
    let _ = reader.get_mut().flush().await;
}

/// Parse and execute one request. Pure over the control handle, so the whole
/// verb surface is testable with no socket.
pub async fn dispatch(request: &[u8], control: &EncoderControl) -> Value {
    let holder_of = |holder: Option<String>| {
        let holder = holder.unwrap_or_default();
        check_lease_holder(&holder)
            .map(|()| holder)
            .map_err(|detail| err("E_ARGS", detail))
    };
    let tier_of = |tier: Option<String>| {
        tier.as_deref()
            .and_then(VideoTier::parse)
            .ok_or_else(|| err("E_ARGS", "tier must be one of thumb, low, grid, main"))
    };
    match commands::parse(request) {
        Ok(EncoderCommand::Get {}) => {
            let a = control.applied();
            ok_reply(&a.state, control, a.restarted, true)
        }
        Ok(EncoderCommand::TierSet { tier }) => match tier_of(tier) {
            Ok(tier) => settle(control, control.request_tier(tier)).await,
            Err(reply) => reply,
        },
        Ok(EncoderCommand::LeaseSet {
            holder,
            tier,
            ttl_s,
            radio,
        }) => {
            let (holder, tier) = match (holder_of(holder), tier_of(tier)) {
                (Ok(holder), Ok(tier)) => (holder, tier),
                (Err(reply), _) | (_, Err(reply)) => return reply,
            };
            let Some(ttl_s) = ttl_s.filter(|n| lease_seconds_in_range(*n)) else {
                return err("E_ARGS", "ttl_s must be an integer from 5 to 120");
            };
            let ttl = Duration::from_secs(ttl_s);
            let generation = if radio == Some(true) {
                control.set_radio_lease(&holder, tier, ttl)
            } else {
                control.set_lease(&holder, tier, ttl)
            };
            settle(control, generation).await
        }
        Ok(EncoderCommand::LeaseRelease { holder }) => match holder_of(holder) {
            Ok(holder) => settle(control, control.release_lease(&holder)).await,
            Err(reply) => reply,
        },
        Ok(EncoderCommand::CeilingSet {
            bitrate_kbps: Some(0),
        }) => err("E_ARGS", "bitrate_kbps must be a positive integer or null"),
        Ok(EncoderCommand::CeilingSet { bitrate_kbps }) => {
            settle(control, control.request_ceiling(bitrate_kbps)).await
        }
        Err(CommandError::UnknownOp(op)) => {
            json!({"ok": false, "error": "E_UNKNOWN_OP", "op": op})
        }
        Err(CommandError::Malformed(e)) => err("E_ARGS", &format!("malformed request: {e}")),
    }
}

/// Wait for the orchestrator to acknowledge `generation`, then answer with what
/// it actually applied. A timeout answers with the resolved target and
/// `applied: false` rather than claiming a switch that may not have happened.
async fn settle(control: &EncoderControl, generation: u64) -> Value {
    match control.wait_applied(generation, APPLY_TIMEOUT).await {
        Some(a) => ok_reply(&a.state, control, a.restarted, true),
        None => {
            let a = control.applied();
            ok_reply(&a.state, control, false, false)
        }
    }
}

fn ok_reply(
    state: &EncoderState,
    control: &EncoderControl,
    restarted: bool,
    applied: bool,
) -> Value {
    json!({
        "ok": true,
        "tier": state.tier.as_str(),
        "dual": state.dual,
        // The base and the leases are read live, so `expires_in_s` is current
        // and a release shows even when it left the encoder untouched.
        "base_tier": control.base_tier().as_str(),
        "leases": control.leases(),
        "ceiling_kbps": state.ceiling_kbps,
        "width": state.width,
        "height": state.height,
        "fps": state.fps,
        "bitrate_kbps": state.bitrate_kbps,
        // The ceiling was accepted but is NOT on the encoder: `bitrate_kbps`
        // above is what the encoder is really running. A caller that reported
        // the ceiling as the live rate would be publishing a number the encoder
        // never received.
        "ceiling_deferred": state.ceiling_deferred,
        "encoder_respawns": state.encoder_respawns,
        "radio_tier": state.radio_tier,
        "restarted": restarted,
        "applied": applied,
    })
}

fn err(code: &str, detail: &str) -> Value {
    json!({"ok": false, "error": code, "detail": detail})
}

#[cfg(test)]
#[path = "ipc_tests.rs"]
mod tests;
