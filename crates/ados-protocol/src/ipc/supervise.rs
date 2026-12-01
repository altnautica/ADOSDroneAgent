//! Supervised accept loops: a listener that is bound until it binds, survives
//! accept errors without spinning, and is re-bound when it breaks.
//!
//! A service socket that gives up after one failed `bind` is dark for the life
//! of the process, and a loop that `continue`s straight past an accept error
//! spins a core under fd exhaustion (EMFILE leaves the listener readable).
//! Every command socket was written with one or the other, so the policy lives
//! here once:
//!
//! - bind is retried every [`RETRY_INTERVAL`], with no cap, until it succeeds
//!   or shutdown fires;
//! - a failed accept pauses [`ACCEPT_ERROR_BACKOFF`] and is logged at most once
//!   per [`ACCEPT_ERROR_LOG_EVERY`];
//! - an accept error that means the listener itself is broken drops it and
//!   binds again.

use std::fmt;
use std::future::Future;
use std::io;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::errno::Errno;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

#[cfg(unix)]
use super::OperatorListener;
use super::ACCEPT_RETRY_BACKOFF;
use crate::shutdown::Shutdown;

/// The fixed recovery cadence of the agent's service loops: re-binding a
/// socket, re-opening a lane, re-trying a refused peer. Fixed and uncapped:
/// the resource is on the same board, so a growing wait only delays recovery.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(3);

/// Pause after a failed `accept`. An accept error (EMFILE, ENFILE, ENOBUFS)
/// leaves the listener ready, so without a pause the loop spins a core.
pub const ACCEPT_ERROR_BACKOFF: Duration = ACCEPT_RETRY_BACKOFF;

/// At most one `accept_failed` line per this window per listener.
pub const ACCEPT_ERROR_LOG_EVERY: Duration = Duration::from_secs(10);

/// At most one `socket_bind_failed` line per this window per socket while the
/// bind keeps failing.
const BIND_ERROR_LOG_EVERY: Duration = Duration::from_secs(60);

/// A listener [`serve_supervised`] can accept from.
///
/// Written as `-> impl Future<..> + Send` rather than `async fn` so the
/// returned future is `Send`: the serve loop runs under `tokio::spawn`.
pub trait Acceptor: Send + Sync + 'static {
    /// One accepted connection.
    type Conn: Send + 'static;

    /// Accept the next connection.
    #[allow(clippy::manual_async_fn)]
    fn accept_conn(&self) -> impl Future<Output = io::Result<Self::Conn>> + Send;
}

#[cfg(unix)]
impl Acceptor for UnixListener {
    type Conn = UnixStream;

    #[allow(clippy::manual_async_fn)]
    fn accept_conn(&self) -> impl Future<Output = io::Result<UnixStream>> + Send {
        async move { self.accept().await.map(|(stream, _)| stream) }
    }
}

#[cfg(unix)]
impl Acceptor for OperatorListener {
    type Conn = UnixStream;

    #[allow(clippy::manual_async_fn)]
    fn accept_conn(&self) -> impl Future<Output = io::Result<UnixStream>> + Send {
        async move { self.accept().await.map(|(stream, _)| stream) }
    }
}

/// Bind with `bind`, retrying every [`RETRY_INTERVAL`] with no cap until it
/// succeeds or `shutdown` fires (`None`). `on_error` sees each failure.
pub async fn bind_until<T, F, Fut>(
    shutdown: &Shutdown,
    mut bind: F,
    mut on_error: impl FnMut(&io::Error),
) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = io::Result<T>>,
{
    loop {
        if shutdown.is_fired() {
            return None;
        }
        match bind().await {
            Ok(bound) => return Some(bound),
            Err(e) => on_error(&e),
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY_INTERVAL) => {}
            _ = shutdown.wait() => return None,
        }
    }
}

/// Counts events and says when one is due to be logged: the first, then at
/// most one per window, carrying the number swallowed since the last line.
#[derive(Debug, Default)]
struct LogGate {
    last_log: Option<Instant>,
    suppressed: u64,
}

impl LogGate {
    /// `Some(suppressed)` when a line is due at `now`.
    fn due(&mut self, now: Instant, every: Duration) -> Option<u64> {
        let due = self
            .last_log
            .is_none_or(|at| now.saturating_duration_since(at) >= every);
        if due {
            let suppressed = self.suppressed;
            self.last_log = Some(now);
            self.suppressed = 0;
            Some(suppressed)
        } else {
            self.suppressed += 1;
            None
        }
    }
}

/// Rate-limited logging plus backoff for failed `accept` calls.
#[derive(Debug, Default)]
pub struct AcceptErrors {
    gate: LogGate,
}

impl AcceptErrors {
    /// Record one failed accept on `listener`: log it unless one was logged in
    /// the last [`ACCEPT_ERROR_LOG_EVERY`], then wait [`ACCEPT_ERROR_BACKOFF`].
    /// Returns whether this call logged.
    pub async fn on_error(&mut self, listener: impl fmt::Display, e: &io::Error) -> bool {
        let logged = match self.gate.due(Instant::now(), ACCEPT_ERROR_LOG_EVERY) {
            Some(suppressed) => {
                tracing::warn!(%listener, error = %e, suppressed, "accept_failed");
                true
            }
            None => false,
        };
        tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
        logged
    }
}

/// Whether an accept error means the listening socket itself is unusable, so
/// it must be dropped and bound again rather than accepted from again.
#[cfg(unix)]
fn listener_is_broken(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error().map(Errno::from_raw),
        Some(Errno::EBADF | Errno::EINVAL | Errno::ENOTSOCK | Errno::EOPNOTSUPP)
    )
}

/// No listener type exists on a host without Unix sockets, so nothing can
/// report a broken one.
#[cfg(not(unix))]
fn listener_is_broken(_e: &io::Error) -> bool {
    false
}

/// Serve a socket until `shutdown` fires: bind with `bind` (retried every
/// [`RETRY_INTERVAL`] while it fails), hand each accepted connection to
/// `handle`, ride out accept errors with [`AcceptErrors`], and bind again when
/// the listener breaks. `name` labels the log lines.
///
/// `handle` runs on the accept loop, so it must not block: spawn the
/// connection's work. The caller removes the socket file after this returns.
pub async fn serve_supervised<L, B, H>(name: &str, mut bind: B, mut handle: H, shutdown: Shutdown)
where
    L: Acceptor,
    B: FnMut() -> io::Result<L>,
    H: FnMut(L::Conn),
{
    let mut accept_errors = AcceptErrors::default();
    let mut bind_errors = LogGate::default();
    loop {
        let bound = bind_until(
            &shutdown,
            || std::future::ready(bind()),
            |e| {
                if let Some(suppressed) = bind_errors.due(Instant::now(), BIND_ERROR_LOG_EVERY) {
                    tracing::warn!(
                        socket = name,
                        error = %e,
                        suppressed,
                        retry_s = RETRY_INTERVAL.as_secs(),
                        "socket_bind_failed"
                    );
                }
            },
        )
        .await;
        let Some(listener) = bound else {
            return;
        };
        bind_errors = LogGate::default();
        tracing::info!(socket = name, "socket_listening");
        loop {
            let accepted = tokio::select! {
                _ = shutdown.wait() => return,
                r = listener.accept_conn() => r,
            };
            match accepted {
                Ok(conn) => handle(conn),
                Err(e) => {
                    accept_errors.on_error(name, &e).await;
                    if listener_is_broken(&e) {
                        tracing::warn!(socket = name, error = %e, "socket_listener_broken_rebinding");
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
#[path = "supervise_tests.rs"]
mod tests;
