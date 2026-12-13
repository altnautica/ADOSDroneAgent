//! The mesh bring-up's request to the supervisor, the owner of role
//! transitions, to move a node with no delivered mesh identity to `direct`.

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const ROLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The supervisor request that moves this node to `direct`.
pub const DIRECT_ROLE_REQUEST: &str =
    r#"{"op": "set_role", "role": "direct", "reason": "mesh_identity_missing"}"#;

/// Ask the supervisor (the owner of role transitions) to move this node to
/// `direct`. Best-effort: an unreachable supervisor is logged.
pub async fn request_direct_role(sock: &Path) {
    let connect = tokio::time::timeout(
        ROLE_REQUEST_TIMEOUT,
        ados_protocol::local_socket::UnixStream::connect(sock),
    );
    let mut stream = match connect.await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            tracing::error!(error = %e, "mesh_role_downgrade_unreachable");
            return;
        }
        Err(_) => {
            tracing::error!("mesh_role_downgrade_unreachable: connect timed out");
            return;
        }
    };
    if let Err(e) = stream
        .write_all(format!("{DIRECT_ROLE_REQUEST}\n").as_bytes())
        .await
    {
        tracing::error!(error = %e, "mesh_role_downgrade_unreachable");
        return;
    }
    let mut reply = String::new();
    let _ = tokio::time::timeout(
        ROLE_REQUEST_TIMEOUT,
        BufReader::new(stream).read_line(&mut reply),
    )
    .await;
    tracing::info!(reply = %reply.trim(), "mesh_role_downgrade_requested");
}
