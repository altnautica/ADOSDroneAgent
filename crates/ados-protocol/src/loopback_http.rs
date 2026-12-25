//! A minimal, bounded HTTP/1.1 GET against a service on the loopback address.
//!
//! The agent's own services expose small local HTTP APIs (mediamtx's control
//! API and its WHEP endpoint). The readers that judge them (the video verdict
//! every status surface reports, the encoder's mediamtx manager) need only a
//! status code and a body, so this is a plain request over a `TcpStream`
//! rather than a client library: bounded in size and in time, so a stalled peer
//! cannot hold the caller.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Connect deadline for a loopback service.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Deadline for the whole request/response exchange once connected.
pub const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Largest response read; a bigger one is refused rather than truncated.
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;

/// The status code and body of a GET on `127.0.0.1:<port><path>`, `None` on
/// connection-refused / timeout / a malformed or oversized response.
/// `authorization` is sent as the `Authorization` header when given.
pub async fn get_status(
    port: u16,
    path: &str,
    authorization: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    request(port, "GET", path, authorization).await
}

/// [`get_status`] for a POST with no body.
pub async fn post_status(
    port: u16,
    path: &str,
    authorization: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    request(port, "POST", path, authorization).await
}

/// One bodyless request. `Connection: close` reads the reply's body to EOF; a
/// chunked body is de-chunked.
async fn request(
    port: u16,
    method: &str,
    path: &str,
    authorization: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    let connect = TcpStream::connect(("127.0.0.1", port));
    let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, connect)
        .await
        .ok()?
        .ok()?;

    let authorization = authorization
        .map(|value| format!("Authorization: {value}\r\n"))
        .unwrap_or_default();
    let length = if method == "GET" {
        ""
    } else {
        "Content-Length: 0\r\n"
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{authorization}{length}Connection: close\r\n\r\n"
    );

    let exchange = async {
        stream.write_all(request.as_bytes()).await.ok()?;
        stream.flush().await.ok()?;
        let mut buf = Vec::new();
        (&mut stream)
            .take(MAX_READ_BYTES + 1)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        (buf.len() as u64 <= MAX_READ_BYTES).then_some(buf)
    };
    let raw = tokio::time::timeout(EXCHANGE_TIMEOUT, exchange)
        .await
        .ok()??;

    // Split status line + headers from the body on the first CRLFCRLF.
    let sep = find_subslice(&raw, b"\r\n\r\n")?;
    let head = &raw[..sep];
    let body = &raw[sep + 4..];

    // The status line is the first line of the head: "HTTP/1.1 200 OK".
    let status_line_end = find_subslice(head, b"\r\n").unwrap_or(head.len());
    let status_line = std::str::from_utf8(&head[..status_line_end]).ok()?;
    let code: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;
    let chunked = String::from_utf8_lossy(head)
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    let body = if chunked {
        de_chunk(body)
    } else {
        body.to_vec()
    };
    Some((code, body))
}

/// De-chunk a `Transfer-Encoding: chunked` body: `<hexlen>\r\n<data>\r\n`
/// repeated until a zero-length chunk.
fn de_chunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(crlf) = find_subslice(rest, b"\r\n") {
        let len = std::str::from_utf8(&rest[..crlf])
            .ok()
            .and_then(|l| usize::from_str_radix(l.trim(), 16).ok())
            .unwrap_or(0);
        if len == 0 {
            break;
        }
        let start = crlf + 2;
        let end = (start + len).min(rest.len());
        out.extend_from_slice(&rest[start..end]);
        rest = rest.get(end + 2..).unwrap_or(&[]);
    }
    out
}

/// Find the first index of `needle` in `haystack`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_subslice_basic() {
        assert_eq!(find_subslice(b"abc\r\n\r\nxyz", b"\r\n\r\n"), Some(3));
        assert_eq!(find_subslice(b"no-sep-here", b"\r\n\r\n"), None);
        assert_eq!(find_subslice(b"", b"x"), None);
    }

    #[test]
    fn de_chunk_joins_the_chunks() {
        assert_eq!(
            de_chunk(b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n"),
            b"Wikipedia"
        );
        assert_eq!(de_chunk(b"0\r\n\r\n"), b"");
    }

    #[tokio::test]
    async fn a_closed_port_is_none() {
        // Bind then drop, so the port is very likely closed.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert!(get_status(port, "/", None).await.is_none());
    }
}
