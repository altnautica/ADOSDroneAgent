//! A minimal, bounded HTTP/1.1 exchange with one of the agent's own services.
//!
//! Most of them answer on the loopback address (mediamtx's control API and its
//! WHEP endpoint); [`exchange`] also reaches the same agent on another node of
//! the ground station's own network. Their callers need only a status code and a
//! body, so this is a plain request over a `TcpStream` rather than a client
//! library: bounded in size and in time, so a stalled peer cannot hold the
//! caller.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Connect deadline for a loopback service.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Deadline for the whole request/response exchange once connected.
pub const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Largest response read; a bigger one is refused rather than truncated.
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;

/// One request. Not `Debug`: its headers carry credentials.
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// Name and value of each header beyond the ones every request has.
    pub headers: &'a [(&'a str, &'a str)],
    /// The JSON body, for a request that has one.
    pub json: Option<&'a [u8]>,
}

/// The status code and body of a GET on `127.0.0.1:<port><path>`, `None` on
/// connection-refused / timeout / a malformed or oversized response.
/// `authorization` is sent as the `Authorization` header when given.
pub async fn get_status(
    port: u16,
    path: &str,
    authorization: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    loopback(port, "GET", path, authorization, None).await
}

/// [`get_status`] for a POST with no body.
pub async fn post_status(
    port: u16,
    path: &str,
    authorization: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    loopback(port, "POST", path, authorization, None).await
}

/// One request to a service on `127.0.0.1:<port>`, answered as [`get_status`].
pub(crate) async fn loopback(
    port: u16,
    method: &str,
    path: &str,
    authorization: Option<&str>,
    json: Option<&[u8]>,
) -> Option<(u16, Vec<u8>)> {
    let authorization = authorization.map(|value| ("Authorization", value));
    let request = Request {
        method,
        path,
        headers: authorization.as_slice(),
        json,
    };
    let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    exchange(peer, CONNECT_TIMEOUT, &request).await
}

/// Send `request` to `peer` and return the status code and body it answers,
/// `None` when it cannot be reached within `connect_timeout`, does not answer
/// within [`EXCHANGE_TIMEOUT`], or answers something malformed or oversized.
///
/// `Connection: close` reads the reply's body to EOF; a chunked body is
/// de-chunked. A header value holding a control character is never sent, since
/// it could carry a second header.
pub async fn exchange(
    peer: SocketAddr,
    connect_timeout: Duration,
    request: &Request<'_>,
) -> Option<(u16, Vec<u8>)> {
    let message = render(peer, request)?;
    let mut stream = tokio::time::timeout(connect_timeout, TcpStream::connect(peer))
        .await
        .ok()?
        .ok()?;

    let exchange = async {
        stream.write_all(&message).await.ok()?;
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

/// The bytes `request` is sent as, `None` when a header value cannot be one.
fn render(peer: SocketAddr, request: &Request<'_>) -> Option<Vec<u8>> {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {peer}\r\n",
        request.method, request.path
    );
    for (name, value) in request.headers {
        if value.bytes().any(|b| b.is_ascii_control()) {
            return None;
        }
        head.extend([name, ": ", value, "\r\n"]);
    }
    if request.json.is_some() {
        head.push_str("Content-Type: application/json\r\n");
    }
    if request.method != "GET" {
        let length = request.json.map_or(0, <[u8]>::len);
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    let mut message = head.into_bytes();
    message.extend_from_slice(request.json.unwrap_or_default());
    Some(message)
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

    #[test]
    fn a_request_carries_its_headers_and_json_and_no_smuggled_header() {
        let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, 9997));
        let request = |value, json| {
            let headers = [("X-ADOS-Key", value)];
            let request = Request {
                method: "PATCH",
                path: "/a",
                headers: &headers,
                json,
            };
            render(peer, &request).map(|m| String::from_utf8(m).unwrap())
        };
        assert_eq!(
            request("k", Some(b"{}")).unwrap(),
            "PATCH /a HTTP/1.1\r\nHost: 127.0.0.1:9997\r\nX-ADOS-Key: k\r\n\
             Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
        );
        assert!(request("k", None)
            .unwrap()
            .contains("\r\nContent-Length: 0\r\n"));
        assert_eq!(request("k\r\nX-Other: 1", None), None);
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
