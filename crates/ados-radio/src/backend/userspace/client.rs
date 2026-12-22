//! Client for the radio driver daemon's local socket.
//!
//! One connection carries requests (answered in order), fire-and-forget
//! transmit frames, and two push streams from the daemon: received frames
//! and adapter events. A reader task splits them: `Rx` and `Event` go to
//! their channels, an `Error` for a transmit frame is counted, and every
//! other message answers the oldest pending request.
//!
//! The connection closes as a whole: when either direction ends, both halves
//! of the socket are released and every waiting request fails. Dropping the
//! client does the same, so the daemon frees the adapters it held.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ados_radio_wire::{
    decode, encode, msg_type, Msg, RxMsg, TxMsg, WireError, MAX_FRAME_LEN, PROTO_VERSION,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};

/// Received frames buffered toward the planes before the daemon's own
/// per-subscriber queue takes over the dropping.
const RX_QUEUE: usize = 1024;
/// Transmit frames buffered toward the socket writer.
const TX_QUEUE: usize = 1024;
/// Queued messages the socket writer sends in one write.
const WRITE_BATCH: usize = 64;
/// Least room offered to each socket read.
const READ_CHUNK: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("radio driver socket: {0}")]
    Io(#[from] std::io::Error),
    #[error("radio driver protocol: {0}")]
    Wire(#[from] WireError),
    #[error("radio driver refused {request:#04x}: code {code}, {message}")]
    Refused {
        request: u8,
        code: u16,
        message: String,
    },
    #[error("radio driver connection closed")]
    Closed,
    #[error("radio driver answered {got:#04x} to {request:#04x}")]
    Unexpected { request: u8, got: u8 },
}

/// Event pushed by the daemon for an adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterEvent {
    pub id: u32,
    pub kind: ados_radio_wire::EventKind,
    pub detail: u32,
}

type Pending = VecDeque<(u8, oneshot::Sender<Result<Msg, ClientError>>)>;

/// State the client and its connection task share.
#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    /// Set under the `pending` lock before the waiters are drained, so a
    /// request either is drained or sees it.
    closed: AtomicBool,
    tx_refused: AtomicU64,
    rx_dropped: AtomicU64,
}

impl Shared {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answer the oldest waiting request.
    fn answer(&self, reply: Result<Msg, ClientError>) {
        if let Some((_, w)) = self.pending().pop_front() {
            let _ = w.send(reply);
        }
    }

    /// Refuse further requests and fail the waiting ones.
    fn close(&self, protocol_error: Option<WireError>) {
        let mut pending = self.pending();
        self.closed.store(true, Ordering::Release);
        for (_, w) in pending.drain(..) {
            let _ = w.send(Err(match &protocol_error {
                Some(e) => ClientError::Wire(e.clone()),
                None => ClientError::Closed,
            }));
        }
    }

    fn dispatch(&self, msg: Msg, rx_tx: &mpsc::Sender<RxMsg>, ev_tx: &mpsc::Sender<AdapterEvent>) {
        match msg {
            Msg::Rx(rx) => {
                // A slow consumer loses frames here rather than stalling the
                // replies queued behind them.
                if let Err(mpsc::error::TrySendError::Full(_)) = rx_tx.try_send(rx) {
                    self.rx_dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            Msg::Event { id, kind, detail } => {
                let _ = ev_tx.try_send(AdapterEvent { id, kind, detail });
            }
            Msg::Error { request_type, .. } if request_type == msg_type::TX => {
                self.tx_refused.fetch_add(1, Ordering::Relaxed);
            }
            Msg::Error {
                request_type,
                code,
                message,
            } => self.answer(Err(ClientError::Refused {
                request: request_type,
                code: code as u16,
                message,
            })),
            other => self.answer(Ok(other)),
        }
    }
}

/// A live connection to the daemon.
pub struct RadiodClient {
    writer: mpsc::Sender<Vec<u8>>,
    shared: Arc<Shared>,
    /// The tasks holding the two halves of the socket.
    tasks: [AbortHandle; 2],
    tx_queued: AtomicU64,
    tx_dropped: AtomicU64,
    daemon_version: String,
}

/// Push streams of a connection.
pub struct Pushes {
    pub rx: mpsc::Receiver<RxMsg>,
    pub events: mpsc::Receiver<AdapterEvent>,
}

impl RadiodClient {
    /// Connect, say hello and check the protocol version.
    pub async fn connect(path: &str, client: &str) -> Result<(Self, Pushes), ClientError> {
        let (rd, wr) = transport::connect(path).await?;
        let (mut c, pushes) = Self::over(rd, wr);
        c.hello(client).await?;
        Ok((c, pushes))
    }

    /// Say hello and check the protocol version; keeps the daemon's version.
    pub async fn hello(&mut self, client: &str) -> Result<(), ClientError> {
        match self
            .request(Msg::Hello {
                proto: PROTO_VERSION,
                client: client.to_owned(),
            })
            .await?
        {
            Msg::HelloAck { daemon_version, .. } => {
                self.daemon_version = daemon_version;
                Ok(())
            }
            other => Err(ClientError::Unexpected {
                request: msg_type::HELLO,
                got: other.type_byte(),
            }),
        }
    }

    /// Version string the daemon reported in its hello.
    pub fn daemon_version(&self) -> &str {
        &self.daemon_version
    }

    /// Run the protocol over an already connected byte stream.
    pub fn over<R, W>(rd: R, wr: W) -> (Self, Pushes)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (wtx, wrx) = mpsc::channel::<Vec<u8>>(TX_QUEUE);
        let (rx_tx, rx_rx) = mpsc::channel(RX_QUEUE);
        let (ev_tx, ev_rx) = mpsc::channel(64);
        let shared: Arc<Shared> = Arc::default();
        let write = tokio::spawn(write_loop(wr, wrx));
        let write_abort = write.abort_handle();
        let read = tokio::spawn(run(rd, write, Arc::clone(&shared), rx_tx, ev_tx));
        (
            Self {
                writer: wtx,
                shared,
                tasks: [read.abort_handle(), write_abort],
                tx_queued: AtomicU64::new(0),
                tx_dropped: AtomicU64::new(0),
                daemon_version: String::new(),
            },
            Pushes {
                rx: rx_rx,
                events: ev_rx,
            },
        )
    }

    /// Send a request and wait for its answer. An `Error` answer becomes
    /// [`ClientError::Refused`]; a dead connection answers
    /// [`ClientError::Closed`].
    pub async fn request(&self, msg: Msg) -> Result<Msg, ClientError> {
        let ty = msg.type_byte();
        let mut buf = Vec::new();
        encode(&msg, &mut buf);
        let (tx, rx) = oneshot::channel();
        // Take the queue slot first: past this point nothing waits until the
        // request is on its way, so a cancelled caller leaves no waiter that
        // has no answer coming.
        let slot = self
            .writer
            .reserve()
            .await
            .map_err(|_| ClientError::Closed)?;
        {
            // One lock over both queues keeps the waiters in wire order.
            let mut pending = self.shared.pending();
            if self.is_closed() {
                return Err(ClientError::Closed);
            }
            pending.push_back((ty, tx));
            slot.send(buf);
        }
        rx.await.map_err(|_| ClientError::Closed)?
    }

    /// Queue one frame for transmission without waiting. A full queue drops
    /// the frame and counts it. Returns whether the frame was queued.
    pub fn send_tx(&self, tx: TxMsg) -> bool {
        let mut buf = Vec::with_capacity(tx.mpdu.len() + 24);
        encode(&Msg::Tx(tx), &mut buf);
        let ok = self.writer.try_send(buf).is_ok();
        let c = if ok {
            &self.tx_queued
        } else {
            &self.tx_dropped
        };
        c.fetch_add(1, Ordering::Relaxed);
        ok
    }

    /// `(queued, dropped locally, refused by the daemon)` transmit counts.
    pub fn tx_counts(&self) -> (u64, u64, u64) {
        (
            self.tx_queued.load(Ordering::Relaxed),
            self.tx_dropped.load(Ordering::Relaxed),
            self.shared.tx_refused.load(Ordering::Relaxed),
        )
    }

    /// Received frames lost because the consumer of [`Pushes::rx`] fell behind.
    pub fn rx_dropped(&self) -> u64 {
        self.shared.rx_dropped.load(Ordering::Relaxed)
    }

    /// The connection to the daemon is gone.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }
}

impl Drop for RadiodClient {
    fn drop(&mut self) {
        // The tasks own the socket; ending them closes it.
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Run the read side until either side ends, then close the connection: a
/// request in flight or made later is answered instead of waiting forever.
async fn run<R: AsyncRead + Unpin>(
    rd: R,
    mut writer: JoinHandle<()>,
    shared: Arc<Shared>,
    rx_tx: mpsc::Sender<RxMsg>,
    ev_tx: mpsc::Sender<AdapterEvent>,
) {
    let protocol_error = tokio::select! {
        e = read_loop(rd, &shared, &rx_tx, &ev_tx) => e,
        _ = &mut writer => None,
    };
    shared.close(protocol_error);
    writer.abort();
}

async fn write_loop<W: AsyncWrite + Unpin>(mut wr: W, mut rx: mpsc::Receiver<Vec<u8>>) {
    let mut batch = Vec::with_capacity(WRITE_BATCH);
    let mut out = Vec::new();
    while rx.recv_many(&mut batch, WRITE_BATCH).await > 0 {
        out.clear();
        for msg in batch.drain(..) {
            out.extend_from_slice(&msg);
        }
        if wr.write_all(&out).await.is_err() {
            break;
        }
    }
}

/// Split the daemon's stream until it ends; returns the protocol error that
/// ended it, if one did.
async fn read_loop<R: AsyncRead + Unpin>(
    mut rd: R,
    shared: &Shared,
    rx_tx: &mpsc::Sender<RxMsg>,
    ev_tx: &mpsc::Sender<AdapterEvent>,
) -> Option<WireError> {
    // Holds the longest unfinished message plus a full read, so it never grows.
    let mut buf = Vec::with_capacity(4 + MAX_FRAME_LEN as usize + READ_CHUNK);
    loop {
        match rd.read_buf(&mut buf).await {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        let mut off = 0;
        loop {
            // A decoded frame owns a copy of its bytes, so a queued one does
            // not keep the read buffer alive.
            match decode(&buf[off..]) {
                Ok((msg, used)) => {
                    off += used;
                    shared.dispatch(msg, rx_tx, ev_tx);
                }
                Err(WireError::Incomplete { .. }) => break,
                Err(e) => {
                    tracing::warn!(error = %e, "radio.client.protocol_error");
                    return Some(e);
                }
            }
        }
        buf.drain(..off);
    }
}

#[cfg(unix)]
mod transport {
    use tokio::io::{ReadHalf, WriteHalf};
    use tokio::net::UnixStream;

    pub async fn connect(
        path: &str,
    ) -> std::io::Result<(ReadHalf<UnixStream>, WriteHalf<UnixStream>)> {
        Ok(tokio::io::split(UnixStream::connect(path).await?))
    }
}

#[cfg(windows)]
mod transport {
    use tokio::io::{ReadHalf, WriteHalf};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

    pub async fn connect(
        path: &str,
    ) -> std::io::Result<(ReadHalf<NamedPipeClient>, WriteHalf<NamedPipeClient>)> {
        Ok(tokio::io::split(ClientOptions::new().open(path)?))
    }
}

#[cfg(test)]
pub(super) mod tests;
