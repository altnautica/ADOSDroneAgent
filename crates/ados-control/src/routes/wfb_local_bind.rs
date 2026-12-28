//! The operator local-radio bind and the unpair.
//!
//! * `POST /api/wfb/pair/local-bind` opens a bind window through the supervisor
//!   control socket's `start_bind` op, which answers once the rendezvous ends.
//!   The rendezvous waits for a peer with no deadline of its own, so the route
//!   caps the wait at `LOCAL_BIND_CAP`; when the cap elapses it sends
//!   `cancel_bind` on a second connection and returns the terminal session the
//!   first connection then reports.
//! * `GET /api/wfb/pair/local-bind` is the latest session (`bind_status`), or `{}`
//!   when none has run or the socket is unreachable.
//! * `POST /api/wfb/pair/local-bind/cancel` stops the in-flight bind (the
//!   operator's Cancel): `cancel_bind` on its own connection, so the blocked
//!   `POST .../local-bind` then answers with the aborted session.
//! * `POST /api/wfb/pair/unpair` wipes both key files and the relay peer secret,
//!   clears the persisted pair fields, disarms auto-pair (so the rig does not
//!   silently re-bind) and restarts the role's radio unit.

use std::path::Path;
use std::time::Duration;

use ados_protocol::commands::SupervisorCommand;
use ados_protocol::local_socket::UnixStream;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use ados_config::store::{section, section_path, update_config};
use ados_control_core::state::AppState;
use ados_protocol::paths::supervisor_sock;

/// How long one local-bind request waits for the rendezvous before cancelling
/// it, so a browser or proxy never cuts the request mid-flight.
const LOCAL_BIND_CAP: Duration = Duration::from_secs(300);

/// Connecting to the local socket is near-instant; a short cap keeps an absent
/// or refusing socket from stalling the request.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// How long to wait for the terminal session after a cancel.
const POST_CANCEL_READ: Duration = Duration::from_secs(10);

/// Bound on the radio unit restart after an unpair.
const RESTART_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Local bind.
// ---------------------------------------------------------------------------

/// The `POST .../local-bind` body. `role` defaults to the node's own bind role.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct LocalBindRequest {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub peer_device_id: Option<String>,
    /// Ground station only: bind the drone to a new fleet key. Every drone
    /// paired before loses the radio link until it is paired again; a bind that
    /// does not land keeps the key. Left out, the station's key is kept.
    #[serde(default)]
    pub rekey: bool,
}

/// Why a start_bind produced no session.
#[derive(Debug, PartialEq)]
enum BindFailure {
    /// The control socket is not reachable; it is the sole producer of sessions.
    Unavailable,
    /// Another bind session is in flight.
    Busy,
    /// The socket reported, or the exchange hit, another failure.
    Failed(String),
}

/// `POST /api/wfb/pair/local-bind` → the bind session, or 400
/// `E_REKEY_GS_ONLY` for a drone asked to replace the fleet key.
pub async fn post_local_bind(
    State(state): State<AppState>,
    Json(req): Json<LocalBindRequest>,
) -> Response {
    let role = match req.role.as_deref() {
        Some(r @ ("drone" | "gs")) => r,
        _ => ados_control_core::wfb_pair_state::bind_role(&state.pairing_paths),
    };
    if req.rekey && role != "gs" {
        return ados_control_core::routes::error::coded(
            StatusCode::BAD_REQUEST,
            "E_REKEY_GS_ONLY",
            "only a ground station holds the fleet key",
        );
    }
    let request = SupervisorCommand::StartBind {
        role: Some(role.to_string()),
        peer_device_id: req.peer_device_id,
        source: Some("operator".into()),
        fleet_id: None,
        fleet_slot: None,
        rekey: req.rekey.then_some(true),
    };
    match start_bind(&supervisor_sock(), &request, LOCAL_BIND_CAP).await {
        Ok(session) => Json(session).into_response(),
        Err(BindFailure::Busy) => ados_control_core::routes::error::coded(
            StatusCode::CONFLICT,
            "E_BIND_IN_PROGRESS",
            "a bind session is already in progress",
        ),
        Err(BindFailure::Unavailable) => ados_control_core::routes::error::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_BIND_UNAVAILABLE",
            "bind control socket unavailable",
        ),
        Err(BindFailure::Failed(message)) => ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_BIND_FAILED",
            message,
        ),
    }
}

/// Run one `start_bind` exchange, capped at `cap`. On the cap, cancel the
/// session on a second connection and return the terminal session the first
/// connection reports (or the latest status snapshot if it reports none).
async fn start_bind(
    sock: &Path,
    request: &(impl serde::Serialize + ?Sized),
    cap: Duration,
) -> Result<Value, BindFailure> {
    let stream = match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(sock)).await {
        Ok(Ok(stream)) => stream,
        _ => {
            tracing::warn!(socket = %sock.display(), "bind control socket unreachable");
            return Err(BindFailure::Unavailable);
        }
    };
    let mut reader = BufReader::new(stream);
    let mut line = serde_json::to_vec(request).map_err(|e| BindFailure::Failed(e.to_string()))?;
    line.push(b'\n');
    reader
        .get_mut()
        .write_all(&line)
        .await
        .map_err(|e| BindFailure::Failed(e.to_string()))?;

    let mut reply = String::new();
    match tokio::time::timeout(cap, reader.read_line(&mut reply)).await {
        Ok(Ok(_)) => return parse_start_reply(&reply),
        Ok(Err(e)) => return Err(BindFailure::Failed(e.to_string())),
        Err(_) => {}
    }

    // The cap elapsed: abort the in-flight session, then collect the terminal
    // session the server answers the original connection with.
    let cancel = ados_control_core::ipc::cmd::roundtrip(
        sock,
        &SupervisorCommand::CancelBind {},
        CONNECT_TIMEOUT,
    )
    .await;
    if let Err(e) = cancel {
        tracing::debug!(?e, "bind cancel failed");
    }
    reply.clear();
    match tokio::time::timeout(POST_CANCEL_READ, reader.read_line(&mut reply)).await {
        Ok(Ok(_)) => match parse_start_reply(&reply) {
            Ok(session) => Ok(session),
            Err(_) => Ok(bind_status(sock).await),
        },
        _ => Ok(bind_status(sock).await),
    }
}

/// Parse a `start_bind` reply line into the session object.
fn parse_start_reply(line: &str) -> Result<Value, BindFailure> {
    if line.trim().is_empty() {
        return Err(BindFailure::Failed(
            "control socket closed connection before replying".to_string(),
        ));
    }
    let reply: Value =
        serde_json::from_str(line.trim()).map_err(|e| BindFailure::Failed(e.to_string()))?;
    if reply.get("ok") == Some(&Value::Bool(false)) {
        let error = reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown bind error");
        return Err(if error == "E_BIND_IN_PROGRESS" {
            BindFailure::Busy
        } else {
            BindFailure::Failed(error.to_string())
        });
    }
    Ok(session_of(&reply))
}

/// A reply's `session`, or `{}` when it carries none.
fn session_of(reply: &Value) -> Value {
    match reply.get("session") {
        Some(Value::Object(s)) if !s.is_empty() => Value::Object(s.clone()),
        _ => json!({}),
    }
}

/// The latest bind session, or `{}` when none ran or the socket is unreachable.
async fn bind_status(sock: &Path) -> Value {
    match ados_control_core::ipc::cmd::roundtrip(
        sock,
        &SupervisorCommand::BindStatus {},
        CONNECT_TIMEOUT,
    )
    .await
    {
        Ok(reply) => session_of(&reply),
        Err(_) => json!({}),
    }
}

/// `GET /api/wfb/pair/local-bind` → the latest bind session, or `{}`.
pub async fn get_local_bind() -> Json<Value> {
    Json(bind_status(&supervisor_sock()).await)
}

/// `POST /api/wfb/pair/local-bind/cancel` answer.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct BindCancelled {
    pub cancelled: bool,
}

/// `POST /api/wfb/pair/unpair` answer. Fields in sorted wire order.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct RadioUnpaired {
    pub paired: bool,
    /// The bind role the node held: `drone` or `gs`.
    pub role: String,
}

/// `POST /api/wfb/pair/local-bind/cancel` → `{cancelled: true}`, or 503 when
/// the control socket is unreachable.
#[allow(clippy::result_large_err)]
pub async fn post_cancel_local_bind() -> Result<Json<BindCancelled>, Response> {
    match cancel_bind(&supervisor_sock()).await {
        Ok(()) => Ok(Json(BindCancelled { cancelled: true })),
        Err(()) => Err(ados_control_core::routes::error::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_BIND_UNAVAILABLE",
            "bind control socket unavailable",
        )),
    }
}

/// Ask the supervisor to abort the in-flight bind session. A cancel with no
/// session in flight is a no-op the socket still acknowledges.
async fn cancel_bind(sock: &Path) -> Result<(), ()> {
    ados_control_core::ipc::cmd::roundtrip(sock, &SupervisorCommand::CancelBind {}, CONNECT_TIMEOUT)
        .await
        .map(|_| ())
        .map_err(|e| tracing::debug!(?e, "bind cancel failed"))
}

// ---------------------------------------------------------------------------
// Unpair.
// ---------------------------------------------------------------------------

/// `POST /api/wfb/pair/unpair` → `{paired: false, role}`.
#[allow(clippy::result_large_err)]
pub async fn post_unpair(State(state): State<AppState>) -> Result<Json<RadioUnpaired>, Response> {
    let paths = state.pairing_paths.clone();
    let role = ados_control_core::wfb_pair_state::bind_role(&paths);
    let cleared = tokio::task::spawn_blocking(move || {
        unpair_at(&paths.config, &paths.wfb_key_dir, &paths.relay_secret, role)
    })
    .await;
    match cleared {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            return Err(ados_control_core::routes::error::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_UNPAIR_FAILED",
                e,
            ))
        }
        Err(e) => {
            return Err(ados_control_core::routes::error::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_UNPAIR_FAILED",
                e.to_string(),
            ))
        }
    }
    let unit = if role == "drone" {
        "ados-wfb.service"
    } else {
        "ados-wfb-rx.service"
    };
    if !ados_control_core::probe::capture_systemctl(&["restart", unit], RESTART_TIMEOUT)
        .await
        .is_ok()
    {
        tracing::warn!(unit, "radio unit restart after unpair failed");
    }
    tracing::warn!(role, "unpair_complete");
    Ok(Json(RadioUnpaired {
        paired: false,
        role: role.to_string(),
    }))
}

/// Remove the key material and clear the persisted pair fields. Both key files
/// go whatever the role: a stale key of the other role is never used but still
/// leaks key material. A key that cannot be removed fails the unpair rather than
/// reporting a rig unpaired while it still holds its key.
fn unpair_at(
    config_path: &Path,
    key_dir: &Path,
    relay_secret: &Path,
    role: &str,
) -> Result<(), String> {
    for path in [
        key_dir.join("tx.key"),
        key_dir.join("rx.key"),
        relay_secret.to_path_buf(),
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    update_config(config_path, |root| {
        use serde_norway::Value as Yaml;
        let wfb = section_path(root, &["video", "wfb"]);
        wfb.remove("paired_with_device_id");
        wfb.remove("paired_at");
        wfb.insert(
            Yaml::String("auto_pair_enabled".to_string()),
            Yaml::Bool(false),
        );
        if role == "gs" {
            let gs = section(root, "ground_station");
            gs.remove("paired_drone_id");
            gs.remove("paired_at");
        }
        Ok(())
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
