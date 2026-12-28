//! Bodies cut into pieces that each prove where they are from.

use std::pin::Pin;
use std::task::{ready, Context, Poll};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use http_body::{Body, Frame, SizeHint};

use crate::key::{LinkKey, MAC_LEN};

/// The most bytes one piece carries, and so the most a receiver holds back
/// before it knows whose they are.
pub const MAX_PIECE: usize = 64 * 1024;

const SIZE_LEN: usize = 4;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Why a sealed body cannot be read on.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("a part of the body is not from the other end of this link")]
    Forged,
    #[error("the body was cut short")]
    Cut,
    #[error(transparent)]
    Body(BoxError),
}

/// Which way a body goes: to the drone or from it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Way {
    Up,
    Down,
}

/// The running count of one body's pieces.
#[derive(Clone)]
struct Pieces {
    key: LinkKey,
    way: Way,
    nonce: String,
    next: u64,
}

impl Pieces {
    fn mac(&self, data: &[u8]) -> [u8; MAC_LEN] {
        self.with(|parts| self.key.mac(parts), data)
    }

    fn verify(&self, data: &[u8], mac: &[u8]) -> bool {
        self.with(|parts| self.key.verify(parts, mac), data)
    }

    fn with<T>(&self, f: impl FnOnce(&[&[u8]]) -> T, data: &[u8]) -> T {
        let way: &[u8] = match self.way {
            Way::Up => b"up",
            Way::Down => b"down",
        };
        let number = self.next.to_string();
        f(&[way, self.nonce.as_bytes(), number.as_bytes(), data])
    }
}

/// A body going out. Every part of it leaves as soon as it is there.
pub struct Sealed<B> {
    inner: B,
    /// `None` hands `inner` on as it is, and once the end piece is out.
    pieces: Option<Pieces>,
    plain: bool,
    waiting: Bytes,
}

impl<B> Sealed<B> {
    pub(crate) fn new(inner: B, key: &LinkKey, way: Way, nonce: &str) -> Self {
        Self {
            inner,
            pieces: Some(Pieces {
                key: key.clone(),
                way,
                nonce: nonce.to_owned(),
                next: 0,
            }),
            plain: false,
            waiting: Bytes::new(),
        }
    }

    /// The body of an answer that has none.
    pub(crate) fn plain(inner: B) -> Self {
        Self {
            inner,
            pieces: None,
            plain: true,
            waiting: Bytes::new(),
        }
    }
}

fn put_piece(out: &mut BytesMut, pieces: &mut Pieces, data: &[u8]) {
    out.reserve(SIZE_LEN + data.len() + MAC_LEN);
    out.put_u32(data.len() as u32);
    out.put_slice(data);
    out.put_slice(&pieces.mac(data));
    pieces.next += 1;
}

impl<B> Body for Sealed<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = SealError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, SealError>>> {
        let this = self.get_mut();
        loop {
            let Some(pieces) = &mut this.pieces else {
                if !this.plain {
                    return Poll::Ready(None);
                }
                let frame = ready!(Pin::new(&mut this.inner).poll_frame(cx));
                return Poll::Ready(frame.map(|f| f.map_err(|e| SealError::Body(e.into()))));
            };
            if !this.waiting.is_empty() {
                let data = this.waiting.split_to(this.waiting.len().min(MAX_PIECE));
                let last = this.waiting.is_empty() && this.inner.is_end_stream();
                let mut out = BytesMut::with_capacity(data.len() + 2 * (SIZE_LEN + MAC_LEN));
                put_piece(&mut out, pieces, &data);
                if last {
                    put_piece(&mut out, pieces, &[]);
                    this.pieces = None;
                }
                return Poll::Ready(Some(Ok(Frame::data(out.freeze()))));
            }
            match ready!(Pin::new(&mut this.inner).poll_frame(cx)) {
                Some(Ok(frame)) => {
                    // Trailers are not carried; an empty part would read as the
                    // end.
                    if let Ok(data) = frame.into_data() {
                        this.waiting = data;
                    }
                }
                Some(Err(e)) => return Poll::Ready(Some(Err(SealError::Body(e.into())))),
                None => {
                    let mut out = BytesMut::new();
                    put_piece(&mut out, pieces, &[]);
                    this.pieces = None;
                    return Poll::Ready(Some(Ok(Frame::data(out.freeze()))));
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self.pieces {
            Some(_) => false,
            None => !self.plain || self.inner.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self.plain {
            true => self.inner.size_hint(),
            false => SizeHint::default(),
        }
    }
}

/// A sealed body coming in, handed on piece by piece as each is found genuine.
pub struct Opened<B> {
    /// `None` for a message that has no body.
    inner: Option<B>,
    pieces: Pieces,
    held: BytesMut,
    ended: bool,
}

impl<B> Opened<B> {
    /// `inner` is `None` for a message that says it has no body: whatever came
    /// with it is not read.
    pub(crate) fn new(inner: Option<B>, key: &LinkKey, way: Way, nonce: &str) -> Self {
        Self {
            ended: inner.is_none(),
            inner,
            pieces: Pieces {
                key: key.clone(),
                way,
                nonce: nonce.to_owned(),
                next: 0,
            },
            held: BytesMut::new(),
        }
    }

    /// The next whole piece held, `None` until there is one.
    fn piece(&mut self) -> Option<Result<Bytes, SealError>> {
        let size = self.held.first_chunk::<SIZE_LEN>()?;
        let size = u32::from_be_bytes(*size) as usize;
        if size > MAX_PIECE {
            return Some(Err(SealError::Forged));
        }
        if self.held.len() < SIZE_LEN + size + MAC_LEN {
            return None;
        }
        self.held.advance(SIZE_LEN);
        let data = self.held.split_to(size).freeze();
        let genuine = self.pieces.verify(&data, &self.held[..MAC_LEN]);
        self.held.advance(MAC_LEN);
        self.pieces.next += 1;
        Some(genuine.then_some(data).ok_or(SealError::Forged))
    }
}

impl<B> Body for Opened<B>
where
    B: Body + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = SealError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, SealError>>> {
        let this = self.get_mut();
        loop {
            if !this.ended {
                match this.piece() {
                    Some(Ok(data)) if data.is_empty() => {
                        this.ended = true;
                        if !this.held.is_empty() {
                            this.inner = None;
                            return Poll::Ready(Some(Err(SealError::Forged)));
                        }
                    }
                    Some(Ok(data)) => return Poll::Ready(Some(Ok(Frame::data(data)))),
                    Some(Err(e)) => {
                        this.inner = None;
                        this.ended = true;
                        return Poll::Ready(Some(Err(e)));
                    }
                    None => {}
                }
            }
            // The connection is only free for the next request once the body
            // has been read to its end.
            let Some(inner) = &mut this.inner else {
                return Poll::Ready(None);
            };
            match ready!(Pin::new(inner).poll_frame(cx)) {
                Some(Ok(frame)) => {
                    let Ok(mut data) = frame.into_data() else {
                        continue;
                    };
                    if this.ended && data.has_remaining() {
                        this.inner = None;
                        return Poll::Ready(Some(Err(SealError::Forged)));
                    }
                    while data.has_remaining() {
                        let part = data.chunk();
                        this.held.extend_from_slice(part);
                        let n = part.len();
                        data.advance(n);
                    }
                }
                Some(Err(e)) => {
                    this.inner = None;
                    this.ended = true;
                    return Poll::Ready(Some(Err(SealError::Body(e.into()))));
                }
                None => {
                    this.inner = None;
                    if this.ended {
                        return Poll::Ready(None);
                    }
                    this.ended = true;
                    return Poll::Ready(Some(Err(SealError::Cut)));
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.ended && self.inner.is_none()
    }
}
