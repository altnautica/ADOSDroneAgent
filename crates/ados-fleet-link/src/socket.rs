//! A WebSocket's connection, signed from the end of its handshake on.
//!
//! The signing sits under the WebSocket: what either side writes after the
//! handshake goes out in records, one per write, and the WebSocket layer above
//! sees the bytes only once their record has been found genuine.
//!
//! A connection knows by itself where the handshake ends, so nothing can slip
//! through in between: the drone's side signs from the byte after its 101 and
//! refuses a request that anything was sent along with, and the station's side
//! hands on and sends nothing after the 101 until the proof on it was checked.

use std::io::{Error, ErrorKind, IoSlice, Result};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll, Waker};

use bytes::{Buf, BufMut, BytesMut};
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::key::LinkKey;
use crate::seal::MAX_PIECE;

/// The bytes of a record's MAC that are sent. Half of an HMAC-SHA256 is as hard
/// to guess as a 128-bit key, and one wrong guess ends the connection.
pub(crate) const TAG_LEN: usize = 16;
const SIZE_LEN: usize = 4;

/// The end of an HTTP head.
const HEAD_END: &[u8; 4] = b"\r\n\r\n";
/// How a head that opens a WebSocket starts.
const SWITCHING: &[u8; 12] = b"HTTP/1.1 101";

/// The keys of one socket, for what the station and what the drone sends.
pub(crate) struct Keys {
    pub(crate) up: LinkKey,
    pub(crate) down: LinkKey,
}

/// Watches bytes go by for the end of the first head.
#[derive(Clone, Copy, Default)]
struct Head {
    matched: usize,
    start: [u8; SWITCHING.len()],
    len: usize,
    ended: bool,
    /// Something came after it.
    past: bool,
}

impl Head {
    /// Take `data`; how much of it belongs to the head.
    fn take(&mut self, data: &[u8]) -> usize {
        if self.ended {
            self.past |= !data.is_empty();
            return 0;
        }
        for (i, byte) in data.iter().enumerate() {
            if let Some(slot) = self.start.get_mut(self.len) {
                *slot = *byte;
                self.len += 1;
            }
            self.matched = match *byte {
                b if b == HEAD_END[self.matched] => self.matched + 1,
                b'\r' => 1,
                _ => 0,
            };
            if self.matched == HEAD_END.len() {
                self.ended = true;
                self.past = i + 1 < data.len();
                return i + 1;
            }
        }
        data.len()
    }
}

/// One direction's records: its key and the number of the next one.
struct Records {
    key: LinkKey,
    next: u64,
}

impl Records {
    fn new(key: LinkKey) -> Self {
        Self { key, next: 0 }
    }

    fn seal(&mut self, data: &[u8], out: &mut BytesMut) {
        out.reserve(SIZE_LEN + data.len() + TAG_LEN);
        out.put_u32(data.len() as u32);
        out.put_slice(data);
        out.put_slice(&self.key.mac(&[&self.next.to_be_bytes(), data])[..TAG_LEN]);
        self.next += 1;
    }

    /// Move the next whole record of `raw` to `plain`; `false` until there is
    /// one.
    fn open(&mut self, raw: &mut BytesMut, plain: &mut BytesMut) -> Result<bool> {
        let Some(size) = raw.first_chunk::<SIZE_LEN>() else {
            return Ok(false);
        };
        let size = u32::from_be_bytes(*size) as usize;
        if size == 0 || size > MAX_PIECE {
            return Err(forged());
        }
        if raw.len() < SIZE_LEN + size + TAG_LEN {
            return Ok(false);
        }
        raw.advance(SIZE_LEN);
        let data = raw.split_to(size);
        let number = self.next.to_be_bytes();
        if !self.key.verify_start(&[&number, &data], &raw[..TAG_LEN]) {
            return Err(forged());
        }
        raw.advance(TAG_LEN);
        self.next += 1;
        *plain = data;
        Ok(true)
    }
}

fn forged() -> Error {
    Error::new(
        ErrorKind::InvalidData,
        "a message on the stream is not from the other end of this link",
    )
}

enum Reading {
    /// Everything is handed on; the head is watched.
    Plain(Head),
    /// Only the head is.
    Head(Head),
    /// Nothing is, until the keys are there.
    Held(Option<Waker>),
    Signed(Records),
}

enum Writing {
    Plain,
    /// Up to the end of the head as it is; then signed, or held without keys.
    Head(Head, Option<Records>),
    Held(Option<Waker>),
    Signed(Records),
}

struct State {
    reading: Reading,
    writing: Writing,
    broken: bool,
}

/// The handle that turns the signing on.
#[derive(Clone)]
pub struct Line(Arc<Mutex<State>>);

impl Line {
    /// Sign from the end of the head that is about to be written. `false` when
    /// the request was not alone on a fresh connection: bytes that came with it
    /// are already past the check.
    pub(crate) fn arm_drone(&self, keys: Keys) -> bool {
        let mut state = self.0.lock();
        let alone = matches!(&state.reading, Reading::Plain(head) if head.ended && !head.past);
        if !alone || !matches!(state.writing, Writing::Plain) {
            return false;
        }
        state.reading = Reading::Signed(Records::new(keys.up));
        state.writing = Writing::Head(Head::default(), Some(Records::new(keys.down)));
        true
    }

    /// Hand on and send what follows the handshake, whose proof held.
    pub(crate) fn arm_station(&self, keys: Keys) -> bool {
        let mut state = self.0.lock();
        let State {
            reading, writing, ..
        } = &mut *state;
        let (Reading::Held(reader), Writing::Held(writer)) = (&mut *reading, &mut *writing) else {
            return false;
        };
        let wakers = [reader.take(), writer.take()];
        *reading = Reading::Signed(Records::new(keys.down));
        *writing = Writing::Signed(Records::new(keys.up));
        drop(state);
        wakers.into_iter().flatten().for_each(Waker::wake);
        true
    }
}

/// A connection that carries a handshake and then, once its [`Line`] is given
/// the keys, signed records.
pub struct LinkStream<S> {
    io: S,
    line: Line,
    /// Read from `io` and not looked at yet.
    raw: BytesMut,
    /// Found genuine and not handed on yet.
    plain: BytesMut,
    /// Signed and not written yet.
    out: BytesMut,
}

impl<S> LinkStream<S> {
    /// The drone's side: a connection like any other until a request on it turns
    /// out to be the ground station's.
    pub fn drone(io: S) -> (Self, Line) {
        Self::new(io, Reading::Plain(Head::default()), Writing::Plain)
    }

    /// The station's side of a connection a WebSocket is opened on.
    pub fn station(io: S) -> (Self, Line) {
        let writing = Writing::Head(Head::default(), None);
        Self::new(io, Reading::Head(Head::default()), writing)
    }

    fn new(io: S, reading: Reading, writing: Writing) -> (Self, Line) {
        let state = State {
            reading,
            writing,
            broken: false,
        };
        let line = Line(Arc::new(Mutex::new(state)));
        let stream = Self {
            io,
            line: line.clone(),
            raw: BytesMut::new(),
            plain: BytesMut::new(),
            out: BytesMut::new(),
        };
        (stream, line)
    }
}

/// Copy as much of `from` as fits.
fn hand_on(from: &mut BytesMut, to: &mut ReadBuf<'_>) {
    let n = from.len().min(to.remaining());
    to.put_slice(&from[..n]);
    from.advance(n);
}

impl<S: AsyncRead + Unpin> LinkStream<S> {
    /// More bytes into `raw`; how many, 0 at the end.
    fn poll_more(&mut self, cx: &mut Context<'_>) -> Poll<Result<usize>> {
        let mut room = [0u8; 8 * 1024];
        let mut buf = ReadBuf::new(&mut room);
        ready!(Pin::new(&mut self.io).poll_read(cx, &mut buf))?;
        self.raw.extend_from_slice(buf.filled());
        Poll::Ready(Ok(buf.filled().len()))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for LinkStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<Result<()>> {
        let this = self.get_mut();
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let shared = this.line.clone();
        loop {
            let mut state = shared.0.lock();
            if state.broken {
                return Poll::Ready(Err(forged()));
            }
            let State {
                reading, writing, ..
            } = &mut *state;
            match reading {
                Reading::Plain(head) => {
                    if !this.raw.is_empty() {
                        hand_on(&mut this.raw, buf);
                        return Poll::Ready(Ok(()));
                    }
                    let before = buf.filled().len();
                    ready!(Pin::new(&mut this.io).poll_read(cx, buf))?;
                    head.take(&buf.filled()[before..]);
                    return Poll::Ready(Ok(()));
                }
                Reading::Head(head) => {
                    if this.raw.is_empty() && ready!(this.poll_more(cx))? == 0 {
                        return Poll::Ready(Ok(()));
                    }
                    let n = this.raw.len().min(buf.remaining());
                    let n = head.take(&this.raw[..n]);
                    buf.put_slice(&this.raw[..n]);
                    this.raw.advance(n);
                    if head.ended {
                        if head.start == *SWITCHING {
                            *reading = Reading::Held(None);
                        } else {
                            // An answer like any other, checked as such.
                            *reading = Reading::Plain(Head::default());
                            *writing = Writing::Plain;
                        }
                    }
                    return Poll::Ready(Ok(()));
                }
                Reading::Held(waker) => {
                    *waker = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                Reading::Signed(records) => {
                    if !this.plain.is_empty() {
                        hand_on(&mut this.plain, buf);
                        return Poll::Ready(Ok(()));
                    }
                    match records.open(&mut this.raw, &mut this.plain) {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(message = records.next, "fleet_link_stream_forged");
                            state.broken = true;
                            return Poll::Ready(Err(e));
                        }
                    }
                    drop(state);
                    if ready!(this.poll_more(cx))? == 0 {
                        return Poll::Ready(match this.raw.is_empty() {
                            true => Ok(()),
                            false => Err(ErrorKind::UnexpectedEof.into()),
                        });
                    }
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> LinkStream<S> {
    /// Write what is signed already.
    fn poll_out(&mut self, cx: &mut Context<'_>) -> Poll<Result<()>> {
        while !self.out.is_empty() {
            let n = ready!(Pin::new(&mut self.io).poll_write(cx, &self.out))?;
            if n == 0 {
                return Poll::Ready(Err(ErrorKind::WriteZero.into()));
            }
            self.out.advance(n);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for LinkStream<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<Result<usize>> {
        let this = self.get_mut();
        let shared = this.line.clone();
        let mut state = shared.0.lock();
        if state.broken {
            return Poll::Ready(Err(forged()));
        }
        match &mut state.writing {
            Writing::Plain => Pin::new(&mut this.io).poll_write(cx, data),
            Writing::Head(head, keys) => {
                let mut ahead = *head;
                let belongs = ahead.take(data);
                let n = ready!(Pin::new(&mut this.io).poll_write(cx, &data[..belongs]))?;
                head.take(&data[..n]);
                if head.ended {
                    state.writing = match keys.take() {
                        Some(records) => Writing::Signed(records),
                        None => Writing::Held(None),
                    };
                }
                Poll::Ready(Ok(n))
            }
            Writing::Held(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            Writing::Signed(records) => {
                ready!(this.poll_out(cx))?;
                let n = data.len().min(MAX_PIECE);
                if n > 0 {
                    records.seal(&data[..n], &mut this.out);
                }
                // What does not leave now does with the next write or flush.
                if let Poll::Ready(Err(e)) = this.poll_out(cx) {
                    return Poll::Ready(Err(e));
                }
                Poll::Ready(Ok(n))
            }
        }
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<Result<usize>> {
        let plain = matches!(self.line.0.lock().writing, Writing::Plain);
        if plain {
            return Pin::new(&mut self.io).poll_write_vectored(cx, parts);
        }
        let first = parts.iter().find(|p| !p.is_empty());
        self.poll_write(cx, first.map_or(&[], |p| p))
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_out(cx))?;
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_out(cx))?;
        Pin::new(&mut this.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
#[path = "socket_tests.rs"]
mod tests;
