//! Client for the radio driver daemon's local socket.
//!
//! One connection carries requests (answered in order), fire-and-forget
//! transmit frames, and two push streams from the daemon: received frames
//! and adapter events. A reader task splits them: `Rx` and `Event` go to
//! their channels, an `Error` for a transmit frame is counted, and every
//! other message answers the oldest pending request.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ados_radio_wire::{
    decode_bytes, encode, msg_type, Msg, RxMsg, TxMsg, WireError, PROTO_VERSION,
};
use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, Mutex};

/// Received frames buffered toward the planes before the daemon's own
/// per-subscriber queue takes over the dropping.
const RX_QUEUE: usize = 4096;
/// Transmit frames buffered toward the socket writer.
const TX_QUEUE: usize = 1024;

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

/// A live connection to the daemon.
pub struct RadiodClient {
    writer: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<Pending>>,
    tx_refused: Arc<AtomicU64>,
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
        let pending: Arc<Mutex<Pending>> = Arc::default();
        let tx_refused = Arc::new(AtomicU64::new(0));
        tokio::spawn(write_loop(wr, wrx));
        tokio::spawn(read_loop(
            rd,
            Arc::clone(&pending),
            rx_tx,
            ev_tx,
            Arc::clone(&tx_refused),
        ));
        (
            Self {
                writer: wtx,
                pending,
                tx_refused,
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
    /// [`ClientError::Refused`].
    pub async fn request(&self, msg: Msg) -> Result<Msg, ClientError> {
        let ty = msg.type_byte();
        let mut buf = Vec::new();
        encode(&msg, &mut buf);
        let (tx, rx) = oneshot::channel();
        {
            // Queue the waiter before the bytes leave, so the answer always
            // finds it.
            let mut p = self.pending.lock().await;
            p.push_back((ty, tx));
            self.writer
                .send(buf)
                .await
                .map_err(|_| ClientError::Closed)?;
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
            self.tx_refused.load(Ordering::Relaxed),
        )
    }

    /// The connection to the daemon is gone (its writer stopped).
    pub fn is_closed(&self) -> bool {
        self.writer.is_closed()
    }
}

async fn write_loop<W: AsyncWrite + Unpin>(mut wr: W, mut rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(buf) = rx.recv().await {
        if wr.write_all(&buf).await.is_err() {
            break;
        }
    }
}

async fn read_loop<R: AsyncRead + Unpin>(
    mut rd: R,
    pending: Arc<Mutex<Pending>>,
    rx_tx: mpsc::Sender<RxMsg>,
    ev_tx: mpsc::Sender<AdapterEvent>,
    tx_refused: Arc<AtomicU64>,
) {
    let mut buf = BytesMut::with_capacity(64 * 1024);
    loop {
        // Decode every complete message; only an unfinished tail is copied
        // back into the read buffer.
        let data: Bytes = buf.split().freeze();
        let mut off = 0;
        loop {
            match decode_bytes(&data.slice(off..)) {
                Ok((msg, used)) => {
                    off += used;
                    dispatch(msg, &pending, &rx_tx, &ev_tx, &tx_refused).await;
                }
                Err(WireError::Incomplete { .. }) => break,
                Err(e) => {
                    tracing::warn!(error = %e, "radio.client.protocol_error");
                    fail_all(&pending, || ClientError::Wire(e.clone())).await;
                    return;
                }
            }
        }
        buf.extend_from_slice(&data[off..]);
        buf.reserve(64 * 1024);
        match rd.read_buf(&mut buf).await {
            Ok(0) | Err(_) => {
                fail_all(&pending, || ClientError::Closed).await;
                return;
            }
            Ok(_) => {}
        }
    }
}

async fn dispatch(
    msg: Msg,
    pending: &Mutex<Pending>,
    rx_tx: &mpsc::Sender<RxMsg>,
    ev_tx: &mpsc::Sender<AdapterEvent>,
    tx_refused: &AtomicU64,
) {
    match msg {
        Msg::Rx(rx) => {
            // A slow consumer loses frames here rather than stalling the
            // replies queued behind them.
            let _ = rx_tx.try_send(rx);
        }
        Msg::Event { id, kind, detail } => {
            let _ = ev_tx.try_send(AdapterEvent { id, kind, detail });
        }
        Msg::Error { request_type, .. } if request_type == msg_type::TX => {
            tx_refused.fetch_add(1, Ordering::Relaxed);
        }
        Msg::Error {
            request_type,
            code,
            message,
        } => {
            if let Some((_, w)) = pending.lock().await.pop_front() {
                let _ = w.send(Err(ClientError::Refused {
                    request: request_type,
                    code: code as u16,
                    message,
                }));
            }
        }
        other => {
            if let Some((_, w)) = pending.lock().await.pop_front() {
                let _ = w.send(Ok(other));
            }
        }
    }
}

async fn fail_all(pending: &Mutex<Pending>, err: impl Fn() -> ClientError) {
    for (_, w) in pending.lock().await.drain(..) {
        let _ = w.send(Err(err()));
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
