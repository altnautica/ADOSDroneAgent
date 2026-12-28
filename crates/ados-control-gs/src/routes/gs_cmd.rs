//! The ground-station data-plane command-socket client.
//!
//! The mesh-write and WFB-pair routes have no in-process pair manager to call
//! from the front; the data-plane service (`ados-groundlink`) owns the gateway
//! preference and the WFB rx-key install/unpair, and exposes them on a Unix
//! command socket. This module is the small client both route modules forward
//! through, over the shared [`crate::ipc::cmd`] exchange. (Role changes go to the
//! supervisor instead; see `gs_mesh_write`.)
//!
//! The reply is returned raw (with its transport `ok` flag intact); each route
//! maps `ok:true`/`ok:false` to its own response shape. An unreachable socket / a
//! read error / a closed-before-reply / an unparseable reply / no reply within
//! the deadline all yield `None` so the caller can take its no-link posture (a
//! 503 — the front cannot drive the systemd/`batctl` work itself).

use std::time::Duration;

use serde_json::Value;

/// A key install restarts the receive unit before the op replies, so the
/// deadline covers a systemd restart rather than an in-memory answer.
const GROUNDLINK_CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// One exchange with the data-plane command socket. Returns the parsed object
/// reply (its `ok` flag intact), or `None` when no object reply arrived within
/// `GROUNDLINK_CMD_TIMEOUT`.
pub async fn groundlink_cmd_roundtrip(request: &(impl serde::Serialize + ?Sized)) -> Option<Value> {
    groundlink_cmd_within(request, GROUNDLINK_CMD_TIMEOUT).await
}

/// [`groundlink_cmd_roundtrip`] for an op that is answered from memory.
pub async fn groundlink_cmd_within(
    request: &(impl serde::Serialize + ?Sized),
    timeout: Duration,
) -> Option<Value> {
    ados_control_core::ipc::cmd::roundtrip_object(
        &ados_protocol::paths::groundlink_cmd_sock(),
        request,
        timeout,
    )
    .await
    .ok()
    .map(Value::Object)
}
