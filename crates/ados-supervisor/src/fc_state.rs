//! Flight-controller state reads shared by the supervisor's safety gates.
//!
//! Anything the supervisor does that can disturb a vehicle in flight (a shared
//! USB hub reset, re-opening a radio bind window) gates on the FC being
//! provably disarmed. An unknown armed state is treated as unsafe.

use std::path::Path;
use std::time::Duration;

/// Extract the FC armed flag from one state-socket snapshot, reading whichever
/// wire form the producer emits (v1 newline JSON or v2 length-prefixed msgpack)
/// via the shared auto-detecting state reader. `None` on a clean EOF, a framing
/// error or a snapshot with no `armed` field.
pub async fn armed_from_state<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) -> Option<bool> {
    ados_protocol::state::read_state_value(reader)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get("armed").and_then(|x| x.as_bool()))
}

/// Read the FC armed state from the vehicle-state socket at `sock` (the MAVLink
/// service pushes a snapshot on connect, then a fresh one at ~10 Hz).
/// `Some(armed)` on a fresh read; `None` when the socket is absent, unreadable,
/// slow (1 s bound per step) or carries no armed field. Callers treat `None`
/// as unsafe (fail-closed).
pub async fn read_fc_armed_at(sock: &Path) -> Option<bool> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(1),
        ados_protocol::local_socket::UnixStream::connect(sock),
    )
    .await
    .ok()?
    .ok()?;
    tokio::time::timeout(Duration::from_secs(1), armed_from_state(&mut stream))
        .await
        .ok()
        .flatten()
}

/// [`read_fc_armed_at`] against the live vehicle-state socket.
pub async fn read_fc_armed() -> Option<bool> {
    read_fc_armed_at(&ados_protocol::paths::state_sock()).await
}

/// Whether this drone may lose one of its links for a moment now.
pub async fn link_may_drop() -> bool {
    link_may_drop_at(&ados_protocol::paths::state_sock()).await
}

async fn link_may_drop_at(sock: &Path) -> bool {
    let state = ados_protocol::armed::read_state_snapshot(sock, Duration::from_secs(1)).await;
    ados_protocol::armed::link_may_drop(state)
}

/// Whether a repair may cut this node's Wi-Fi now. Only a drone flies on it:
/// every other node may at any time.
///
/// A Betaflight or iNav controller sends no heartbeat and says whether it is
/// armed only while something polls it. Without its word the repair runs: such a
/// drone is flown by its own transmitter, and it would otherwise never get a
/// broken Wi-Fi back.
#[cfg(target_os = "linux")]
pub async fn wifi_repair_may_run() -> bool {
    let sock = ados_protocol::paths::state_sock();
    wifi_repair_may_run_on(&ados_config::node_profile(), &sock).await
}

#[cfg(any(target_os = "linux", all(test, unix)))]
async fn wifi_repair_may_run_on(profile: &str, sock: &Path) -> bool {
    if profile != "drone" {
        return true;
    }
    let state = ados_protocol::armed::read_state_snapshot(sock, Duration::from_secs(1)).await;
    let flown_by_transmitter = state.as_ref().is_some_and(|(_, state)| {
        let armed = |key: &str| state[key].as_bool() == Some(true);
        state["fc_variant"].is_string() && !armed("fc_msp_armed") && !armed("armed")
    });
    flown_by_transmitter || ados_protocol::armed::link_may_drop(state)
}

#[cfg(test)]
mod tests;
