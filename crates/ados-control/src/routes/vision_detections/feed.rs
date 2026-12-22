//! One engine connection shared by every detections stream: each batch is read,
//! decoded and encoded once, then handed to the streams as refcounted text.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use ados_protocol::local_socket::UnixStream;
use axum::extract::ws::Utf8Bytes;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use super::{is_fresh_at, read_batch, Frame};

/// Connect attempts made while the engine comes up.
const CONNECT_ATTEMPTS: u32 = 5;
const CONNECT_RETRY: Duration = Duration::from_millis(500);
/// Batches a slow stream may fall behind before it skips the oldest.
const BACKLOG: usize = 8;

/// The live feed per engine socket. Held weakly: the streams own it.
static FEEDS: LazyLock<Mutex<HashMap<PathBuf, Weak<Feed>>>> = LazyLock::new(Mutex::default);

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One encoded batch and its capture time.
#[derive(Clone)]
struct Encoded {
    text: Utf8Bytes,
    ts_ms: Option<i64>,
}

/// One engine connection's reader and what a joining stream needs from it.
struct Feed {
    /// Never read: a new stream's receiver is made from it. It holds no
    /// sender, so the streams see the feed close when the reader ends.
    batches: broadcast::Receiver<Encoded>,
    /// The newest batch, replayed to a joining stream as the engine replays it
    /// to a new connection.
    newest: Arc<Mutex<Option<Encoded>>>,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Feed {
    fn spawn(mut engine: UnixStream) -> Self {
        let (tx, batches) = broadcast::channel(BACKLOG);
        let newest = Arc::new(Mutex::new(None));
        let latest = Arc::clone(&newest);
        let reader = tokio::spawn(async move {
            loop {
                let batch = match read_batch(&mut engine).await {
                    Ok(Frame::Batch(batch)) => batch,
                    Ok(Frame::Malformed) => continue,
                    Ok(Frame::BadLength) | Err(_) => return,
                };
                let Ok(text) = serde_json::to_string(&batch) else {
                    continue;
                };
                let encoded = Encoded {
                    text: text.into(),
                    ts_ms: batch.get("ts_ms").and_then(serde_json::Value::as_i64),
                };
                // Under the lock a joining stream takes, so it sees each batch
                // once: replayed or received.
                let mut newest = locked(&latest);
                let _ = tx.send(encoded.clone());
                *newest = Some(encoded);
            }
        });
        Self {
            batches,
            newest,
            reader,
        }
    }
}

/// One stream's place in the feed.
pub(super) struct Batches {
    replay: Option<Encoded>,
    rx: broadcast::Receiver<Encoded>,
    _feed: Arc<Feed>,
}

impl Batches {
    fn of(feed: Arc<Feed>) -> Self {
        let newest = locked(&feed.newest);
        let (replay, rx) = (newest.clone(), feed.batches.resubscribe());
        drop(newest);
        Self {
            replay,
            rx,
            _feed: feed,
        }
    }

    /// The next batch that is still current; `None` once the engine is gone.
    pub(super) async fn next(&mut self) -> Option<Utf8Bytes> {
        loop {
            let batch = match self.replay.take() {
                Some(batch) => batch,
                None => match self.rx.recv().await {
                    Ok(batch) => batch,
                    // Only the newest matters to an overlay.
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return None,
                },
            };
            if is_fresh_at(batch.ts_ms) {
                return Some(batch.text);
            }
        }
    }
}

/// The live feed of `socket`, if one is running.
fn live(feeds: &HashMap<PathBuf, Weak<Feed>>, socket: &Path) -> Option<Arc<Feed>> {
    feeds
        .get(socket)
        .and_then(Weak::upgrade)
        .filter(|f| !f.reader.is_finished())
}

/// Join the feed of the engine socket at `socket`, connecting it when no
/// stream has.
pub(super) async fn join(socket: &Path) -> std::io::Result<Batches> {
    if let Some(feed) = live(&locked(&FEEDS), socket) {
        return Ok(Batches::of(feed));
    }
    let engine = connect_with_retry(socket).await?;
    let mut feeds = locked(&FEEDS);
    // Another stream may have connected meanwhile: one feed is enough.
    let feed = live(&feeds, socket).unwrap_or_else(|| Arc::new(Feed::spawn(engine)));
    feeds.insert(socket.to_path_buf(), Arc::downgrade(&feed));
    drop(feeds);
    Ok(Batches::of(feed))
}

async fn connect_with_retry(socket: &Path) -> std::io::Result<UnixStream> {
    let mut attempt = 1;
    loop {
        match UnixStream::connect(socket).await {
            Ok(s) => return Ok(s),
            Err(e) if attempt >= CONNECT_ATTEMPTS => return Err(e),
            Err(_) => {
                attempt += 1;
                tokio::time::sleep(CONNECT_RETRY).await;
            }
        }
    }
}
