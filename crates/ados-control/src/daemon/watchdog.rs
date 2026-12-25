//! The systemd watchdog ping, sent only while the front answers.
//!
//! A runtime that still runs its timers can have a front that serves nobody, so
//! the ping is gated on a loopback `/healthz` request rather than on the timer.

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// How long the front has to answer the probe.
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

const REQUEST: &[u8] = b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";

/// What one connection to the front showed.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Healthy,
    /// Accepted and closed with no reply: the edge refuses connections past
    /// its loopback cap this way, so the accept loop runs but the routes are
    /// not shown to.
    Refused,
    Dead,
}

async fn ask(mut conn: impl AsyncRead + AsyncWrite + Unpin) -> Answer {
    if conn.write_all(REQUEST).await.is_err() {
        return Answer::Refused;
    }
    let mut head = [0u8; 12];
    match conn.read_exact(&mut head).await {
        Ok(_) if &head == b"HTTP/1.1 200" => Answer::Healthy,
        Ok(_) => Answer::Dead,
        Err(_) => Answer::Refused,
    }
}

/// Whether the front answers `/healthz` within [`ANSWER_WITHIN`]. Asked over the
/// TCP port the network reaches; a connection refused at the cap is settled over
/// the control socket, which has none, so clients holding loopback connections
/// open cannot get a working front restarted.
pub(super) async fn front_answers(port: u16, control_socket: &Path) -> bool {
    let probe = async {
        let answer = match tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
            Ok(conn) => ask(conn).await,
            Err(_) => Answer::Dead,
        };
        match answer {
            Answer::Healthy => true,
            Answer::Dead => false,
            Answer::Refused => match tokio::net::UnixStream::connect(control_socket).await {
                Ok(conn) => ask(conn).await == Answer::Healthy,
                Err(_) => false,
            },
        }
    };
    tokio::time::timeout(ANSWER_WITHIN, probe)
        .await
        .unwrap_or(false)
}

/// Ping the watchdog every `every` while the front answers. Without an answer
/// the ping is withheld, and systemd restarts the unit at its `WatchdogSec`.
pub(super) async fn run(every: Duration, port: u16, control_socket: std::path::PathBuf) {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if front_answers(port, &control_socket).await {
            ados_service::notify::watchdog();
        } else {
            tracing::error!(port, "the front did not answer its own health check");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A listener that answers every connection with `reply` (`None`: accepts
    /// and never answers).
    async fn front(reply: Option<&'static [u8]>) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                match reply {
                    Some(reply) => {
                        let mut req = [0u8; 256];
                        let _ = conn.read(&mut req).await;
                        let _ = conn.write_all(reply).await;
                    }
                    None => held.push(conn),
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn the_ping_is_withheld_unless_the_front_answers() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert!(front_answers(front(Some(ok)).await, &sock).await);
        let failing = b"HTTP/1.1 503 Service Unavailable\r\n\r\n";
        assert!(!front_answers(front(Some(failing)).await, &sock).await);
        // A wedged front accepts and never answers.
        let started = std::time::Instant::now();
        assert!(!front_answers(front(None).await, &sock).await);
        assert!(started.elapsed() < ANSWER_WITHIN * 2);
    }

    /// Connections closed at the cap are settled on the control socket.
    #[tokio::test]
    async fn a_front_at_its_connection_cap_is_judged_on_the_control_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let capped = front(Some(b"")).await;
        assert!(!front_answers(capped, &sock).await);
        let control = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = control.accept().await.unwrap();
                let mut req = [0u8; 256];
                let _ = conn.read(&mut req).await;
                let _ = conn.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
            }
        });
        assert!(front_answers(capped, &sock).await);
    }
}
