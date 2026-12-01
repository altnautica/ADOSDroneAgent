//! The client stream of the agent's local command, state and event sockets.
//!
//! On Unix this is [`tokio::net::UnixStream`] itself. Hosts without Unix
//! sockets get a stand-in whose `connect` always fails with
//! [`std::io::ErrorKind::Unsupported`], so a client reads as "service absent"
//! there, the same as a node whose service is not running, and the neutral
//! code around the connect compiles unchanged on every host.

#[cfg(unix)]
pub use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
#[cfg(unix)]
pub use tokio::net::UnixStream;

#[cfg(not(unix))]
pub use unsupported::UnixStream;

/// The read half of [`UnixStream::into_split`].
#[cfg(not(unix))]
pub type OwnedReadHalf = UnixStream;

/// The write half of [`UnixStream::into_split`].
#[cfg(not(unix))]
pub type OwnedWriteHalf = UnixStream;

#[cfg(not(unix))]
mod unsupported {
    use std::io;
    use std::path::Path;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "unix sockets are unavailable on this platform",
        )
    }

    /// A Unix-socket stream on a host without Unix sockets. [`connect`]
    /// always fails, so no value of it is ever handed out; every I/O call on
    /// one fails the same way.
    ///
    /// [`connect`]: UnixStream::connect
    #[derive(Debug)]
    pub struct UnixStream {
        _private: (),
    }

    impl UnixStream {
        /// Always fails: this host has no Unix sockets.
        pub async fn connect(_path: impl AsRef<Path>) -> io::Result<UnixStream> {
            Err(unsupported())
        }

        /// Split into owned read and write halves.
        pub fn into_split(self) -> (UnixStream, UnixStream) {
            (self, UnixStream { _private: () })
        }
    }

    impl AsyncRead for UnixStream {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(unsupported()))
        }
    }

    impl AsyncWrite for UnixStream {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(unsupported()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(unsupported()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(unsupported()))
        }
    }
}
