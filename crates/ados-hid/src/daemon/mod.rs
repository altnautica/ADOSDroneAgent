//! The bodies of the crate's binaries, one module per binary.

pub mod input;
pub mod pic;

pub use input::run as run_input;
pub use pic::run as run_pic;

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// The systemd keep-alive cadence: a third of the units' `WatchdogSec=30`, so
/// two missed pings in a row do not restart a healthy daemon.
const KEEPALIVE_EVERY: Duration = Duration::from_secs(10);
/// How long the daemon's own socket may take to answer its keep-alive probe.
const PROBE_BOUND: Duration = Duration::from_secs(2);

/// The keep-alive ticker, first due one period after start (the socket is
/// bound by then).
fn keepalive_interval() -> tokio::time::Interval {
    let start = tokio::time::Instant::now() + KEEPALIVE_EVERY;
    let mut tick = tokio::time::interval_at(start, KEEPALIVE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick
}

/// Whether the daemon's own command socket answers `request` within
/// [`PROBE_BOUND`]: the proof of work behind the systemd keep-alive.
async fn socket_answers(sock: &Path, request: &[u8]) -> bool {
    let probe = async {
        let mut stream = UnixStream::connect(sock).await?;
        stream.write_all(request).await?;
        stream.write_all(b"\n").await?;
        let mut reply = [0u8; 1];
        stream.read_exact(&mut reply).await
    };
    matches!(tokio::time::timeout(PROBE_BOUND, probe).await, Ok(Ok(_)))
}

/// Map a daemon body's result to the process exit code the way a
/// `fn main() -> Result<()>` reports it: `Error: {err:?}` on stderr, status 1.
fn exit_code(result: anyhow::Result<()>) -> std::process::ExitCode {
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::shutdown::Shutdown;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// The keep-alive is fed only while the arbiter really answers: a socket
    /// that is absent, or an arbiter locked up behind it, withholds it.
    #[tokio::test]
    async fn the_probe_fails_when_the_socket_is_dark_or_the_arbiter_is_stuck() {
        const GET_STATE: &[u8] = br#"{"op":"get_state"}"#;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pic.sock");
        assert!(!socket_answers(&sock, GET_STATE).await);

        let arbiter = Arc::new(Mutex::new(ados_hmi::pic::PicArbiter::new()));
        let server = tokio::spawn({
            let (arbiter, sock) = (arbiter.clone(), sock.clone());
            async move {
                let buttons = ados_hmi::eventbus::ButtonEventBus::new();
                crate::pic_ipc::serve(arbiter, buttons, &sock, None, Shutdown::new()).await
            }
        });
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(socket_answers(&sock, GET_STATE).await);

        let _held = arbiter.lock().await;
        assert!(!socket_answers(&sock, GET_STATE).await);
        server.abort();
    }
}
