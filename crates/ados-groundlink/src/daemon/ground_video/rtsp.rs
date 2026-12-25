//! A minimal RTSP publisher: one H.264 track, RTP interleaved in the TCP
//! connection, onto a path of the local mediamtx.
//!
//! mediamtx holds RTP that arrived over UDP back for up to 64 packets at every
//! sequence gap, to reorder it. RTP published over TCP is passed on as it
//! comes, which is right here: the radio receiver already delivers in order, so
//! a packet its FEC could not recover never arrives late.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Budget for connecting and announcing the track.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// Budget for handing one packet to mediamtx. Past it mediamtx has stopped
/// reading and the session is given up.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// An RTSP reply larger than this is not one.
const MAX_REPLY: usize = 16 * 1024;

/// The track: H.264 at payload type 96. SPS and PPS arrive in-band with every
/// keyframe, so the description carries none.
const SDP: &str = "v=0\r\n\
    o=- 0 0 IN IP4 127.0.0.1\r\n\
    s=ados-ground\r\n\
    c=IN IP4 127.0.0.1\r\n\
    t=0 0\r\n\
    m=video 0 RTP/AVP 96\r\n\
    a=rtpmap:96 H264/90000\r\n\
    a=fmtp:96 packetization-mode=1\r\n\
    a=control:streamid=0\r\n";

/// A publishing session. Dropping it ends the publication.
pub struct RtspPublisher {
    stream: TcpStream,
    /// The interleaved frame being sent, reused between packets.
    frame: Vec<u8>,
}

impl RtspPublisher {
    /// Connect to `addr` and start publishing on `path`.
    pub async fn connect(addr: SocketAddr, path: &str) -> io::Result<Self> {
        tokio::time::timeout(HANDSHAKE_TIMEOUT, Self::handshake(addr, path)).await?
    }

    async fn handshake(addr: SocketAddr, path: &str) -> io::Result<Self> {
        let mut stream = TcpStream::connect(addr).await?;
        stream.set_nodelay(true)?;
        let url = format!("rtsp://{addr}/{path}");
        request(
            &mut stream,
            &format!(
                "ANNOUNCE {url} RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\n\
                 Content-Length: {}\r\n\r\n{SDP}",
                SDP.len()
            ),
        )
        .await?;
        let reply = request(
            &mut stream,
            &format!(
                "SETUP {url}/streamid=0 RTSP/1.0\r\nCSeq: 2\r\n\
                 Transport: RTP/AVP/TCP;unicast;interleaved=0-1;mode=record\r\n\r\n"
            ),
        )
        .await?;
        let session = session_id(&reply)
            .ok_or_else(|| io::Error::other("the RTSP SETUP reply names no session"))?;
        request(
            &mut stream,
            &format!(
                "RECORD {url} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
            ),
        )
        .await?;
        Ok(Self {
            stream,
            frame: Vec::new(),
        })
    }

    /// Send one RTP packet.
    pub async fn send(&mut self, rtp: &[u8]) -> io::Result<()> {
        let len = u16::try_from(rtp.len()).map_err(io::Error::other)?;
        self.frame.clear();
        self.frame.extend_from_slice(&[b'$', 0]);
        self.frame.extend_from_slice(&len.to_be_bytes());
        self.frame.extend_from_slice(rtp);
        tokio::time::timeout(WRITE_TIMEOUT, self.stream.write_all(&self.frame)).await?
    }

    /// Resolve once the server has closed the session, reading and discarding
    /// whatever it sends until then. Cancel-safe.
    pub async fn closed(&mut self) {
        let mut scratch = [0u8; 1024];
        while matches!(self.stream.read(&mut scratch).await, Ok(n) if n > 0) {}
    }
}

/// Send one request and read its reply's head, failing on any status but 200.
/// None of the three replies used here carries a body.
async fn request(stream: &mut TcpStream, text: &str) -> io::Result<String> {
    stream.write_all(text.as_bytes()).await?;
    let mut reply = Vec::new();
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(end) = reply.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if reply.len() > MAX_REPLY {
            return Err(io::Error::other("the RTSP reply has no end"));
        }
        match stream.read(&mut chunk).await? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => reply.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&reply[..end]).into_owned();
    let status = head.lines().next().unwrap_or_default();
    if status.split_whitespace().nth(1) == Some("200") {
        Ok(head)
    } else {
        Err(io::Error::other(format!("RTSP request refused: {status}")))
    }
}

/// The session id of a reply, without its parameters.
fn session_id(head: &str) -> Option<&str> {
    let value = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("session").then_some(value)
    })?;
    let id = value.split(';').next()?.trim();
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_id_is_read_without_its_parameters() {
        let head = "RTSP/1.0 200 OK\r\nCSeq: 2\r\nsession: 5f3a;timeout=60";
        assert_eq!(session_id(head), Some("5f3a"));
        assert_eq!(session_id("RTSP/1.0 200 OK\r\nCSeq: 2"), None);
        assert_eq!(session_id("RTSP/1.0 200 OK\r\nSession: ;timeout=60"), None);
    }
}
