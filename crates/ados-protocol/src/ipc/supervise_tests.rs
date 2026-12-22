use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::*;

/// A listener that fails its next accepts with the queued errors before
/// delegating to a real one. A live `accept()` fails only under process-wide
/// fd exhaustion, which cannot be induced without breaking every other test.
struct Flaky {
    inner: UnixListener,
    errors: Mutex<Vec<io::Error>>,
}

impl Acceptor for Flaky {
    type Conn = UnixStream;

    #[allow(clippy::manual_async_fn)]
    fn accept_conn(&self) -> impl Future<Output = io::Result<UnixStream>> + Send {
        async move {
            let queued = self.errors.lock().unwrap().pop();
            if let Some(e) = queued {
                return Err(e);
            }
            self.inner.accept().await.map(|(s, _)| s)
        }
    }
}

fn bind_fresh(path: &Path) -> io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    UnixListener::bind(path)
}

/// Spawn a server over `path` whose first listener fails its first accepts
/// with `first_errors`. Returns the bind count and the accepted connections.
fn spawn_flaky(
    path: PathBuf,
    first_errors: Vec<io::Error>,
    shutdown: Shutdown,
) -> (Arc<AtomicUsize>, mpsc::UnboundedReceiver<UnixStream>) {
    let binds = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::unbounded_channel();
    let counter = Arc::clone(&binds);
    let mut first_errors = Some(first_errors);
    tokio::spawn(async move {
        serve_supervised(
            "flaky",
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(Flaky {
                    inner: bind_fresh(&path)?,
                    errors: Mutex::new(first_errors.take().unwrap_or_default()),
                })
            },
            move |conn| {
                let _ = tx.send(conn);
            },
            shutdown,
        )
        .await;
    });
    (binds, rx)
}

async fn connect_soon(path: &Path, within: Duration) -> UnixStream {
    tokio::time::timeout(within, async {
        loop {
            if let Ok(s) = UnixStream::connect(path).await {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the socket never accepted a connection")
}

/// The case a one-shot bind loses for good: the run directory does not exist
/// yet when the service starts. The server must come up on its own once it
/// does, within one retry interval.
#[tokio::test]
async fn a_socket_whose_directory_appears_late_is_served_within_one_retry() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("late");
    let path = parent.join("cmd.sock");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let shutdown = Shutdown::new();
    let start = Instant::now();
    {
        let (path, shutdown) = (path.clone(), shutdown.clone());
        tokio::spawn(async move {
            serve_supervised(
                "late",
                || UnixListener::bind(&path),
                move |conn| {
                    let _ = tx.send(conn);
                },
                shutdown,
            )
            .await;
        });
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::create_dir_all(&parent).unwrap();

    let deadline = Duration::from_secs(4).saturating_sub(start.elapsed());
    let _client = connect_soon(&path, deadline).await;
    let accepted = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    assert!(
        matches!(accepted, Ok(Some(_))),
        "the server never handled the client"
    );
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "took {:?}",
        start.elapsed()
    );
    shutdown.trigger();
}

/// A command socket served over a directory that is not there yet answers a
/// request once the directory appears.
#[tokio::test]
async fn a_supervised_rpc_socket_answers_after_a_late_bind() {
    use crate::ipc::{read_newline_line, serve_rpc_supervised};
    use tokio::io::AsyncWriteExt;

    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("run");
    // A file where the run directory belongs: the bind cannot create it.
    std::fs::write(&blocker, b"").unwrap();
    let path = blocker.join("cmd.sock");
    let shutdown = Shutdown::new();
    let server = {
        let (path, shutdown) = (path.clone(), shutdown.clone());
        tokio::spawn(async move {
            serve_rpc_supervised(
                "late-rpc",
                &path,
                64,
                |req: Vec<u8>| async move { [b"echo:", &req[..]].concat() },
                shutdown,
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    std::fs::remove_file(&blocker).unwrap();

    let mut client = connect_soon(&path, RETRY_INTERVAL + Duration::from_secs(2)).await;
    client.write_all(b"ping\n").await.unwrap();
    let line = read_newline_line(&mut client, 64).await.unwrap();
    assert_eq!(line.as_deref(), Some(&b"echo:ping"[..]));

    shutdown.trigger();
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .expect("shutdown ends the server")
        .unwrap();
}

#[tokio::test]
async fn transient_accept_errors_back_off_and_keep_the_listener() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("emfile.sock");
    let shutdown = Shutdown::new();
    // 24 == EMFILE.
    let errors = (0..3).map(|_| io::Error::from_raw_os_error(24)).collect();
    let (binds, mut rx) = spawn_flaky(path.clone(), errors, shutdown.clone());

    let _client = connect_soon(&path, Duration::from_secs(2)).await;
    let accepted = tokio::time::timeout(ACCEPT_ERROR_BACKOFF * 6, rx.recv()).await;
    assert!(
        matches!(accepted, Ok(Some(_))),
        "the client after the errors was not served"
    );
    assert_eq!(
        binds.load(Ordering::SeqCst),
        1,
        "a transient error must not re-bind"
    );
    shutdown.trigger();
}

#[tokio::test]
async fn a_broken_listener_is_bound_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ebadf.sock");
    let shutdown = Shutdown::new();
    let errors = vec![io::Error::from_raw_os_error(Errno::EBADF as i32)];
    let (binds, mut rx) = spawn_flaky(path.clone(), errors, shutdown.clone());

    // A client that connected to the broken listener's backlog would be
    // dropped with it, so connect once the second bind has happened.
    tokio::time::timeout(Duration::from_secs(2), async {
        while binds.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a broken listener must be re-bound");
    let _client = connect_soon(&path, Duration::from_secs(2)).await;
    let accepted = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
    assert!(
        matches!(accepted, Ok(Some(_))),
        "the re-bound listener did not serve"
    );
    assert_eq!(binds.load(Ordering::SeqCst), 2, "re-bound exactly once");
    shutdown.trigger();
}

#[tokio::test]
async fn shutdown_stops_a_server_that_is_still_trying_to_bind() {
    let shutdown = Shutdown::new();
    let server = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            serve_supervised(
                "never",
                || UnixListener::bind("/nonexistent-ados-dir/never.sock"),
                |_conn| {},
                shutdown,
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    shutdown.trigger();
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .expect("shutdown must interrupt the bind retry")
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn accept_errors_back_off_and_log_once_per_window() {
    let mut errors = AcceptErrors::default();
    let e = io::Error::from_raw_os_error(24);
    let start = tokio::time::Instant::now();
    let mut logged = 0;
    for _ in 0..5 {
        if errors.on_error(4560, &e).await {
            logged += 1;
        }
    }
    assert!(
        start.elapsed() >= ACCEPT_ERROR_BACKOFF * 5,
        "each failed accept must pause"
    );
    assert_eq!(logged, 1, "a burst of failures logs one line per window");
}

#[test]
fn only_a_broken_listener_is_rebound() {
    for errno in [
        Errno::EBADF,
        Errno::EINVAL,
        Errno::ENOTSOCK,
        Errno::EOPNOTSUPP,
    ] {
        assert!(listener_is_broken(&io::Error::from_raw_os_error(
            errno as i32
        )));
    }
    for errno in [
        Errno::EMFILE,
        Errno::ENFILE,
        Errno::ENOBUFS,
        Errno::ECONNABORTED,
    ] {
        assert!(!listener_is_broken(&io::Error::from_raw_os_error(
            errno as i32
        )));
    }
}
