//! Supervisor control socket — the cross-process trigger seam for the work that
//! lives in this process: the bind FSM and the ground-station role transition.
//!
//! The bind orchestrator and the role transition run in this (supervisor)
//! process, but they are triggered from the REST front, the Python
//! ground-station role manager and the cloud auto-pair supervisor, which run in
//! OTHER processes. They reach it
//! over the Unix socket `ados_protocol::paths::SUPERVISOR_SOCK` under the run dir, speaking one newline-JSON request →
//! newline-JSON response per connection:
//!   - `{"op":"start_bind","role":"drone","peer_device_id":null,"source":"operator",
//!      "fleet_id":1,"fleet_slot":3}`; a ground station also takes
//!     `"rekey":true`, which replaces its fleet key
//!     → blocks for the whole rendezvous → `{"ok":true,"session":{…to_json…}}`
//!     or `{"ok":false,"error":"E_BIND_IN_PROGRESS"}` when one already runs, or
//!     `E_REKEY_GS_ONLY` for a drone asked to replace the key.
//!   - `{"op":"bind_status"}` → `{"ok":true,"session":{…}|null}`.
//!   - `{"op":"cancel_bind"}` → aborts the in-flight session → `{"ok":true}`.
//!   - `{"op":"set_role","role":"relay","reason":"rest"}` → blocks for the
//!     transition → `{"ok":true,"role","previous","units_started",
//!     "units_stopped","ts_ms","noop"}`, or `{"ok":false,"error":…}` for a
//!     refused one (`E_INVALID_ROLE`, `E_PROFILE_MISMATCH`, `E_BIND_IN_PROGRESS`).
//!
//! `cancel_bind` arrives on a SEPARATE connection from the blocked `start_bind`,
//! so it routes through [`BindOrchestrator::cancel_current`] (a notify), not the
//! per-call cancel future. The caller applies its own wall-clock timeout and
//! fires `cancel_bind` on timeout.
//!
//! `set_role` is handed to the supervisor loop, which owns the service table,
//! and runs there to completion: a requester that disconnects, or that is killed
//! because it ran inside a unit the transition stopped, does not cut it short.

use std::path::Path;
use std::sync::Arc;

use ados_protocol::commands::{self, SupervisorCommand};
use tokio::sync::{mpsc, oneshot};

use serde_json::{json, Value};

use super::orchestrator::{BindOrchestrator, BindStartError};
use super::BindRole;
use crate::role::RoleRequest;
use ados_link_model::config::FleetIdentity;

/// Cap on a single request line so a malformed client can't grow the buffer.
const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Fixed wait between attempts to bind a command socket that failed to bind.
pub const SOCKET_BIND_RETRY: std::time::Duration = std::time::Duration::from_secs(3);

/// Build the fleet assignment to persist with the key, or `None` when the
/// caller supplied no complete assignment.
///
/// BOTH halves are required: a slot without a fleet is unaddressable and a
/// fleet without a slot leaves a drone parked, so a half-filled request writes
/// nothing rather than half an identity over a working one. Pure, so the
/// partial-input rule is unit-testable without a socket.
fn fleet_from_request(fleet_id: Option<u16>, fleet_slot: Option<u8>) -> Option<FleetIdentity> {
    match (fleet_id, fleet_slot) {
        (Some(fleet_id), Some(fleet_slot)) => Some(FleetIdentity {
            fleet_id,
            fleet_slot,
        }),
        _ => None,
    }
}

/// Bind the control socket and serve requests for the life of the process. Run
/// as its own task from the supervisor main loop. The shared helper removes a
/// stale socket first and chmods it 0660 (root-owned; the api + cloud services
/// run as root on target).
///
/// A bind that fails is retried on a fixed [`SOCKET_BIND_RETRY`] interval until
/// it succeeds: this socket is how the GCS pairing route reaches the bind FSM,
/// and a supervisor that gave up on it at boot could not be paired until
/// someone restarted it by hand.
///
/// The wire is one newline-JSON request → one newline-JSON response per
/// connection, so the shared one-shot RPC server owns the accept loop and the
/// framing; this module supplies only the parse + route via [`dispatch`]. A
/// blocking `start_bind` runs on its connection's own task, so a concurrent
/// `cancel_bind` on a separate connection is still accepted and handled.
pub async fn serve(
    orch: Arc<BindOrchestrator>,
    roles: mpsc::Sender<RoleRequest>,
    sock_path: &Path,
) {
    let listener = loop {
        match ados_protocol::ipc::bind_command_socket(sock_path, 0o660) {
            Ok(l) => break l,
            Err(e) => {
                tracing::warn!(
                    path = %sock_path.display(),
                    error = %e,
                    "supervisor control socket bind failed; retrying"
                );
                tokio::time::sleep(SOCKET_BIND_RETRY).await;
            }
        }
    };
    tracing::info!(path = %sock_path.display(), "supervisor control socket listening");
    ados_protocol::ipc::serve_rpc(listener, MAX_REQUEST_BYTES, move |req: Vec<u8>| {
        let orch = orch.clone();
        let roles = roles.clone();
        async move {
            let resp = dispatch(&req, &orch, &roles).await;
            serde_json::to_vec(&resp)
                .unwrap_or_else(|_| br#"{"ok":false,"error":"E_ENCODE"}"#.to_vec())
        }
    })
    .await;
}

/// Parse + route one request. Pure async over the orchestrator handle and the
/// supervisor loop's role channel — unit-testable without a socket.
async fn dispatch(
    line: &[u8],
    orch: &Arc<BindOrchestrator>,
    roles: &mpsc::Sender<RoleRequest>,
) -> Value {
    match commands::parse(line) {
        Ok(SupervisorCommand::StartBind {
            role,
            peer_device_id,
            source,
            fleet_id,
            fleet_slot,
            rekey,
        }) => {
            let Some(role) = role.as_deref().and_then(BindRole::parse) else {
                return json!({"ok": false, "error": "E_BAD_ROLE"});
            };
            let rekey = rekey.unwrap_or(false);
            if rekey && role != BindRole::Gs {
                return json!({"ok": false, "error": "E_REKEY_GS_ONLY"});
            }
            let source = source.as_deref().unwrap_or("operator");
            let fleet = fleet_from_request(fleet_id, fleet_slot);
            match orch
                .start_local_bind(
                    role,
                    peer_device_id,
                    source,
                    fleet,
                    rekey,
                    std::future::pending::<()>(),
                )
                .await
            {
                Ok(session) => json!({"ok": true, "session": session}),
                Err(BindStartError::Busy) => {
                    json!({"ok": false, "error": "E_BIND_IN_PROGRESS"})
                }
            }
        }
        Ok(SupervisorCommand::BindStatus {}) => json!({"ok": true, "session": orch.status().await}),
        Ok(SupervisorCommand::CancelBind {}) => {
            orch.cancel_current();
            json!({"ok": true})
        }
        Ok(SupervisorCommand::SetRole { role, reason }) => {
            let Some(target) = role.filter(|r| !r.is_empty()) else {
                return json!({"ok": false, "error": "E_MISSING_ROLE"});
            };
            let (reply, answer) = oneshot::channel();
            let request = RoleRequest {
                target,
                reason: reason.unwrap_or_else(|| "operator".to_string()),
                reply,
            };
            if roles.send(request).await.is_err() {
                return json!({"ok": false, "error": "E_SUPERVISOR_STOPPING"});
            }
            answer
                .await
                .unwrap_or_else(|_| json!({"ok": false, "error": "E_SUPERVISOR_STOPPING"}))
        }
        Err(e) => e.reply(),
    }
}

#[cfg(test)]
mod tests;
