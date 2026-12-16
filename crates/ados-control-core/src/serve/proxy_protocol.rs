//! The PROXY protocol v2 header the tailnet HTTPS publish puts in front of
//! every connection it forwards to the loopback listener.
//!
//! Tailscale terminates TLS for `https://<node>.<tailnet>` and forwards the
//! plain connection to `127.0.0.1:8443`, opening it with a binary PROXY v2
//! header that names the real client and the address it reached. Without it
//! every tailnet caller would arrive from loopback and read as the on-box
//! operator. The listener reads the header before anything else and stamps
//! its source as the peer and its destination as the local address, so the
//! edge classifies the tailnet caller from its real addresses.
//!
//! Only the `PROXY` command over TCP on IPv4 or IPv6 is accepted. A `LOCAL`
//! command (a health check that names no client), another family, a bad
//! signature or a short header closes the connection.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use tokio::io::{AsyncRead, AsyncReadExt};

/// The 12-byte signature every v2 header starts with.
pub const SIGNATURE: [u8; 12] = [
    0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A,
];

/// The fixed part: signature, version/command, family, address length.
const FIXED_LEN: usize = 16;

/// The longest address block accepted (the addresses plus any TLVs).
const MAX_BLOCK_LEN: usize = 1024;

/// The client and the address it reached, as the header states them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyHeader {
    pub source: SocketAddr,
    pub destination: SocketAddr,
}

/// Why a header was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyError {
    /// The connection did not open with the v2 signature.
    BadSignature,
    /// Not protocol version 2, or an unknown command.
    BadVersion,
    /// A `LOCAL` command: no client address to classify.
    Local,
    /// Not TCP over IPv4 or IPv6.
    UnsupportedFamily,
    /// The header ended early, or its address block is too short or too long.
    Truncated,
}

/// Parse a complete header: the 16 fixed bytes and the address block they
/// announce.
pub fn parse_v2(fixed: &[u8; FIXED_LEN], block: &[u8]) -> Result<ProxyHeader, ProxyError> {
    if fixed[..12] != SIGNATURE {
        return Err(ProxyError::BadSignature);
    }
    let ver_cmd = fixed[12];
    if ver_cmd >> 4 != 2 {
        return Err(ProxyError::BadVersion);
    }
    match ver_cmd & 0x0F {
        0x0 => return Err(ProxyError::Local),
        0x1 => {}
        _ => return Err(ProxyError::BadVersion),
    }
    let port = |at: usize| u16::from_be_bytes([block[at], block[at + 1]]);
    match fixed[13] {
        // TCP over IPv4: src addr, dst addr, src port, dst port.
        0x11 => {
            if block.len() < 12 {
                return Err(ProxyError::Truncated);
            }
            let src = Ipv4Addr::new(block[0], block[1], block[2], block[3]);
            let dst = Ipv4Addr::new(block[4], block[5], block[6], block[7]);
            Ok(ProxyHeader {
                source: SocketAddr::new(IpAddr::V4(src), port(8)),
                destination: SocketAddr::new(IpAddr::V4(dst), port(10)),
            })
        }
        // TCP over IPv6.
        0x21 => {
            if block.len() < 36 {
                return Err(ProxyError::Truncated);
            }
            let v6 = |at: usize| {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&block[at..at + 16]);
                Ipv6Addr::from(octets)
            };
            Ok(ProxyHeader {
                source: SocketAddr::new(IpAddr::V6(v6(0)), port(32)),
                destination: SocketAddr::new(IpAddr::V6(v6(16)), port(34)),
            })
        }
        _ => Err(ProxyError::UnsupportedFamily),
    }
}

/// Read and parse the header from the start of `stream`, consuming exactly
/// its bytes so the request that follows is left unread.
pub async fn read_v2<R: AsyncRead + Unpin>(stream: &mut R) -> Result<ProxyHeader, ProxyError> {
    let mut fixed = [0u8; FIXED_LEN];
    stream
        .read_exact(&mut fixed)
        .await
        .map_err(|_| ProxyError::Truncated)?;
    if fixed[..12] != SIGNATURE {
        return Err(ProxyError::BadSignature);
    }
    let len = usize::from(u16::from_be_bytes([fixed[14], fixed[15]]));
    if len > MAX_BLOCK_LEN {
        return Err(ProxyError::Truncated);
    }
    let mut block = vec![0u8; len];
    stream
        .read_exact(&mut block)
        .await
        .map_err(|_| ProxyError::Truncated)?;
    parse_v2(&fixed, &block)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(ver_cmd: u8, family: u8, block: &[u8]) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        out.push(ver_cmd);
        out.push(family);
        out.extend_from_slice(&(block.len() as u16).to_be_bytes());
        out.extend_from_slice(block);
        out
    }

    fn v4_block() -> Vec<u8> {
        let mut b = vec![100, 127, 255, 254, 100, 64, 0, 1];
        b.extend_from_slice(&50123u16.to_be_bytes());
        b.extend_from_slice(&8443u16.to_be_bytes());
        b
    }

    #[tokio::test]
    async fn a_v4_header_names_the_client_and_leaves_the_request_unread() {
        let mut bytes = header(0x21, 0x11, &v4_block());
        bytes.extend_from_slice(b"GET / HTTP/1.1\r\n");
        let mut stream = bytes.as_slice();
        let h = read_v2(&mut stream).await.expect("valid header");
        assert_eq!(h.source, "100.127.255.254:50123".parse().unwrap());
        assert_eq!(h.destination, "100.64.0.1:8443".parse().unwrap());
        assert_eq!(stream, b"GET / HTTP/1.1\r\n");
    }

    #[tokio::test]
    async fn a_v6_header_with_trailing_tlvs_is_read() {
        let src: Ipv6Addr = "fd7a:115c:a1e0::20".parse().unwrap();
        let dst: Ipv6Addr = "fd7a:115c:a1e0::10".parse().unwrap();
        let mut block = src.octets().to_vec();
        block.extend_from_slice(&dst.octets());
        block.extend_from_slice(&443u16.to_be_bytes());
        block.extend_from_slice(&8443u16.to_be_bytes());
        // A NOOP TLV (type 0x04) after the addresses.
        block.extend_from_slice(&[0x04, 0x00, 0x01, 0x00]);
        let bytes = header(0x21, 0x21, &block);
        let h = read_v2(&mut bytes.as_slice()).await.expect("valid header");
        assert_eq!(h.source, SocketAddr::new(IpAddr::V6(src), 443));
        assert_eq!(h.destination, SocketAddr::new(IpAddr::V6(dst), 8443));
    }

    #[tokio::test]
    async fn a_connection_without_the_signature_is_refused() {
        let mut bytes = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n".to_vec();
        bytes.resize(32, b' ');
        assert_eq!(
            read_v2(&mut bytes.as_slice()).await,
            Err(ProxyError::BadSignature)
        );
    }

    #[tokio::test]
    async fn a_truncated_header_is_refused() {
        let full = header(0x21, 0x11, &v4_block());
        assert_eq!(read_v2(&mut &full[..10]).await, Err(ProxyError::Truncated));
        assert_eq!(
            read_v2(&mut &full[..full.len() - 3]).await,
            Err(ProxyError::Truncated)
        );
        // An address block shorter than the family needs.
        let short = header(0x21, 0x11, &[100, 127, 255, 254]);
        assert_eq!(
            read_v2(&mut short.as_slice()).await,
            Err(ProxyError::Truncated)
        );
    }

    #[tokio::test]
    async fn a_local_command_is_refused() {
        let bytes = header(0x20, 0x00, &[]);
        assert_eq!(read_v2(&mut bytes.as_slice()).await, Err(ProxyError::Local));
    }

    #[tokio::test]
    async fn other_versions_and_families_are_refused() {
        let v1 = header(0x11, 0x11, &v4_block());
        assert_eq!(
            read_v2(&mut v1.as_slice()).await,
            Err(ProxyError::BadVersion)
        );
        let udp = header(0x21, 0x12, &v4_block());
        assert_eq!(
            read_v2(&mut udp.as_slice()).await,
            Err(ProxyError::UnsupportedFamily)
        );
    }
}
