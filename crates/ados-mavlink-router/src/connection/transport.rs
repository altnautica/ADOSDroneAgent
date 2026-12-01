//! FC transport: serial discovery + baud probe, TCP/UDP for SITL, and the
//! low-level write/persist helpers shared by the connection FSM.
//!
//! A duplex MAVLink byte transport is serial, TCP, or (datagram) UDP. Reading
//! and writing go through the boxed [`AsyncRead`]/[`AsyncWrite`] halves below, so
//! the run loop is transport-agnostic. Serial is the default on the dev rigs;
//! the `tcp:`/`udp:` connection strings exist for SITL.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use ados_protocol::mavlink::ardupilotmega::MavMessage;
use ados_protocol::mavlink::{self};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::UdpSocket;
use tokio_serial::{SerialPortBuilderExt, SerialPortType, SerialStream};

use super::framing::{count_msp_frame_starts, extract_frames};

/// A duplex MAVLink byte transport: serial, TCP, or (datagram) UDP. Reading and
/// writing go through the boxed [`AsyncRead`]/[`AsyncWrite`] halves below, so the
/// run loop is transport-agnostic. Serial is the default on the dev rigs; the
/// `tcp:`/`udp:` connection strings exist for SITL.
pub(crate) type BoxedReadHalf = Pin<Box<dyn AsyncRead + Send + Unpin>>;
pub type BoxedWriteHalf = Pin<Box<dyn AsyncWrite + Send + Unpin>>;

/// Wraps a connected [`UdpSocket`] as a duplex byte stream. MAVLink datagrams
/// arrive one frame per packet, so a read yields one datagram's bytes and a
/// write sends one datagram. The socket is connected to the peer first so plain
/// `send`/`recv` reach it.
pub(crate) struct UdpAdapter {
    pub(crate) sock: std::sync::Arc<UdpSocket>,
}

impl AsyncRead for UdpAdapter {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.sock.poll_recv(cx, buf)
    }
}

impl AsyncWrite for UdpAdapter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.sock.poll_send(cx, data)
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Serial device name prefixes scanned when no explicit port is configured.
const SERIAL_PREFIXES: &[&str] = &[
    "/dev/ttyACM",
    "/dev/ttyAMA",
    "/dev/ttyUSB",
    "/dev/ttyS",
    // Allwinner SoC UARTs (sunxi BSP kernels name them ttyAS*).
    "/dev/ttyAS",
    "/dev/tty.usbmodem",
    "/dev/tty.usbserial",
];

/// Baud rates probed in order (most-common-first so the usual case early-outs
/// fast), falling back to [`BAUD_FALLBACK`] when none yields a HEARTBEAT. 115200
/// is the common USB-CDC / UART default, 921600 the high-rate telemetry UART,
/// 57600 the legacy radio default; the tail covers the less common rates a
/// UART-attached FC may use. A USB-CDC ACM device ignores the requested baud
/// (bytes flow at native USB rate), so widening this list helps real-UART FCs,
/// not a USB-VCP board — for that, the MSP sniff in [`probe_baud`] is the signal.
pub(crate) const BAUD_CANDIDATES: &[u32] = &[115200, 921600, 57600, 230400, 1500000, 38400, 19200];
pub(crate) const BAUD_FALLBACK: u32 = 57600;

/// How long to listen for an FC heartbeat (or MSP traffic) at each candidate
/// baud. A real ArduPilot/PX4 HEARTBEAT is 1 Hz, so this window catches one with
/// margin while bounding the worst-case sweep over the candidate list.
const PROBE_WINDOW: Duration = Duration::from_millis(1500);

/// How long the WiFi-backpack UDP listen waits for the first datagram before
/// the open attempt reports failure (the run loop backs off and retries). A
/// live backpack streams continuously — MAVLink heartbeats at 1 Hz minimum —
/// so a silent window means the module is not talking yet, not that the wait
/// was too short.
const BACKPACK_LISTEN_WINDOW: Duration = Duration::from_secs(3);

/// The outcome of probing a single candidate baud.
pub(crate) enum ProbeOutcome {
    /// A MAVLink HEARTBEAT decoded — this baud is the live FC link.
    Heartbeat,
    /// MSP frame starts were seen (and no HEARTBEAT). The FC is emitting MSP, not
    /// MAVLink, so no baud will ever yield a HEARTBEAT — the caller stops the
    /// sweep and opens here so the read loop surfaces the `msp_detected` hint.
    Msp,
    /// Neither a HEARTBEAT nor MSP traffic within the window.
    None,
}

/// Current ISO-8601 UTC timestamp, e.g. `2026-05-28T15:28:23.880948Z`.
pub(crate) fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Whether an enumerated serial port is a candidate FC link: a USB device
/// (regardless of its device-node name) OR a name matching a known serial
/// prefix. A single gate, so a typed USB port whose name does not match a
/// prefix (a USB gadget serial node, a vendor `ttymxc*`, a by-id symlink) is
/// not silently dropped.
pub(crate) fn is_candidate_port(port_type: &SerialPortType, name: &str) -> bool {
    matches!(port_type, SerialPortType::UsbPort(_))
        || SERIAL_PREFIXES.iter().any(|pre| name.starts_with(pre))
}

/// Whether two serial-device paths name the same device node. A literal match
/// wins; otherwise both paths are canonicalized so a symlink spelling
/// (`/dev/serial/by-id/…` vs `/dev/ttyUSB0`) still compares equal. When either
/// path cannot be resolved (node absent, non-Linux host) the check degrades to
/// the literal compare — it never guesses two distinct spellings equal.
pub(crate) fn same_device(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Identify an MSP flight controller (Betaflight / iNav) from the USB descriptor
/// of an opened serial port, by reading the device's `product`/`manufacturer`
/// strings out of sysfs. Returns `Some("betaflight")` / `Some("inav")` for a
/// recognised MSP board, else `None` (a MAVLink or unknown FC). This is the
/// passive signal that a Betaflight-over-USB board is attached even though it
/// emits nothing until polled (so the byte sniff never sees it). A `udp:`/`tcp:`
/// network FC or a non-USB serial node has no descriptor and returns `None`.
#[cfg(target_os = "linux")]
pub(crate) fn fc_variant_for_port(path: &str) -> Option<String> {
    let node = std::path::Path::new(path).file_name()?.to_str()?;
    // `/sys/class/tty/<node>/device` points at the USB *interface*; the
    // product/manufacturer strings live one or more levels up on the USB device.
    let mut cur = std::fs::canonicalize(format!("/sys/class/tty/{node}/device")).ok()?;
    for _ in 0..6 {
        let product = std::fs::read_to_string(cur.join("product")).unwrap_or_default();
        let manufacturer = std::fs::read_to_string(cur.join("manufacturer")).unwrap_or_default();
        let hay = format!("{product} {manufacturer}").to_ascii_lowercase();
        if !hay.trim().is_empty() {
            // Reached the USB device level (it carries the strings).
            if hay.contains("betaflight") {
                return Some("betaflight".to_string());
            }
            if hay.contains("inav") {
                return Some("inav".to_string());
            }
            return None;
        }
        cur = cur.parent()?.to_path_buf();
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn fc_variant_for_port(_path: &str) -> Option<String> {
    None
}

/// Write the full buffer and flush it, surfacing the first io error so the
/// caller can log it. Split out from `send_bytes` so a writer can be swapped
/// for a fault-injecting one in tests.
pub(crate) async fn write_then_flush(w: &mut BoxedWriteHalf, data: &[u8]) -> std::io::Result<()> {
    w.write_all(data).await?;
    w.flush().await
}

/// The latest serialised snapshot per file waiting to be written, in the order
/// first queued, and whether a writer is already draining them.
#[derive(Default)]
struct PersistQueue {
    pending: std::collections::VecDeque<(std::path::PathBuf, Vec<u8>)>,
    writing: bool,
}

/// Writes the parameter cache to disk off the reactor, one write at a time,
/// newest snapshot wins.
///
/// A change outside a sweep is persisted at once, so a bulk parameter write
/// from a ground station produces a burst of snapshots. Handing each to its own
/// blocking task let several writers truncate and rename the same temp file
/// concurrently: a reader could catch a half-written cache and an older
/// snapshot could be renamed in last. Here a single writer drains the queue; a
/// snapshot that arrives while it is busy replaces the one waiting for the same
/// file, so the last write to land is always the newest state. Different files
/// are written in the order they were first queued: the cache an FC change
/// cleared lands before the identity that change recorded.
#[derive(Clone)]
pub(crate) struct ParamPersister {
    queue: std::sync::Arc<std::sync::Mutex<PersistQueue>>,
    write: fn(&std::path::Path, &[u8]) -> std::io::Result<()>,
}

impl ParamPersister {
    pub(crate) fn new() -> Self {
        Self::with_writer(crate::param_cache::write_atomic)
    }

    fn with_writer(write: fn(&std::path::Path, &[u8]) -> std::io::Result<()>) -> Self {
        Self {
            queue: std::sync::Arc::new(std::sync::Mutex::new(PersistQueue::default())),
            write,
        }
    }

    /// Queue `body` for `path` and start the writer if none is running. Never
    /// blocks the caller on the disk.
    pub(crate) fn persist(&self, path: std::path::PathBuf, body: Vec<u8>) {
        {
            let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
            match q.pending.iter_mut().find(|(queued, _)| *queued == path) {
                Some(slot) => slot.1 = body,
                None => q.pending.push_back((path, body)),
            }
            if q.writing {
                return;
            }
            q.writing = true;
        }
        let queue = self.queue.clone();
        let write = self.write;
        tokio::task::spawn_blocking(move || loop {
            let next = {
                let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
                match q.pending.pop_front() {
                    Some(next) => next,
                    None => {
                        q.writing = false;
                        return;
                    }
                }
            };
            if let Err(e) = write(&next.0, &next.1) {
                tracing::warn!(error = %e, "param_cache_save_failed");
            }
        });
    }
}

/// Open a serial port at the given baud as an async stream, claimed
/// exclusively (TIOCEXCL) so no other process can open the FC port while this
/// router holds it.
pub(crate) fn open_serial(port: &str, baud: u32) -> Option<SerialStream> {
    let mut stream = tokio_serial::new(port, baud).open_native_async().ok()?;
    claim_exclusive(&mut stream, port);
    Some(stream)
}

/// Set TIOCEXCL on an open port. A failure is logged and the link is kept: an
/// FC link without the exclusive flag still works, it is just not protected
/// from a second opener.
#[cfg(unix)]
fn claim_exclusive(stream: &mut SerialStream, port: &str) {
    if let Err(e) = stream.set_exclusive(true) {
        tracing::warn!(port, error = %e, "fc_serial_exclusive_failed");
    }
}

#[cfg(not(unix))]
fn claim_exclusive(_stream: &mut SerialStream, _port: &str) {}

/// Split a serial stream into the boxed read/write halves the run loop expects.
pub(crate) fn split_serial(
    stream: SerialStream,
    port: String,
    baud: u32,
) -> (BoxedReadHalf, BoxedWriteHalf, String, u32) {
    let (rd, wr) = tokio::io::split(stream);
    (Box::pin(rd), Box::pin(wr), port, baud)
}

/// Open the MAVLink-over-ELRS WiFi-backpack ingest: bind the given local UDP
/// port (all interfaces — the backpack arrives over WiFi), wait bounded for
/// the first datagram, and lock the socket to that peer. `None` when the bind
/// fails (the port is taken) or nothing talks within the window; the caller's
/// reconnect backoff owns the retry.
pub(crate) async fn open_udp_listen(
    port: u16,
) -> Option<(BoxedReadHalf, BoxedWriteHalf, String, u32)> {
    let sock = match UdpSocket::bind(("0.0.0.0", port)).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(port, error = %e, "fc_udp_listen_bind_failed");
            return None;
        }
    };
    udp_listen_lock_first_peer(sock, BACKPACK_LISTEN_WINDOW).await
}

/// The testable half of [`open_udp_listen`]: peek the first datagram on an
/// already-bound socket, connect the socket to its sender so the write half
/// reaches the module, and wrap it as the duplex transport (label
/// `udpin:<local-addr>`, baud 0). The first datagram is peeked, not consumed,
/// so it stays queued for the read loop — the leading bytes of the MAVLink
/// stream are never dropped by the handshake.
pub(crate) async fn udp_listen_lock_first_peer(
    sock: UdpSocket,
    window: Duration,
) -> Option<(BoxedReadHalf, BoxedWriteHalf, String, u32)> {
    let local = sock.local_addr().ok()?;
    // Windows fails a peek into a buffer shorter than the datagram
    // (WSAEMSGSIZE) instead of truncating it, so it peeks into a buffer that
    // holds the largest UDP payload.
    #[cfg(not(windows))]
    let mut probe = [0u8; 1];
    #[cfg(windows)]
    let mut probe = vec![0u8; 65_536];
    let peer = match tokio::time::timeout(window, sock.peek_from(&mut probe)).await {
        Ok(Ok((_, peer))) => peer,
        Ok(Err(e)) => {
            tracing::warn!(local = %local, error = %e, "fc_udp_listen_peek_failed");
            return None;
        }
        Err(_) => {
            tracing::info!(local = %local, "fc_udp_listen_no_traffic");
            return None;
        }
    };
    if let Err(e) = sock.connect(peer).await {
        tracing::warn!(local = %local, peer = %peer, error = %e, "fc_udp_listen_connect_failed");
        return None;
    }
    tracing::info!(local = %local, peer = %peer, "fc_udp_listen_locked_to_peer");
    let sock = std::sync::Arc::new(sock);
    let (rd, wr) = tokio::io::split(UdpAdapter { sock });
    let label = format!("udpin:{local}");
    Some((Box::pin(rd), Box::pin(wr), label, 0))
}

/// A parsed network connection target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NetSpec {
    Tcp(String),
    Udp(String),
}

/// Parse a `tcp:host:port` or `udp:host:port` connection string into a
/// `host:port` address. A bare host with no port defaults to 14550 (the
/// conventional MAVLink UDP port). Returns `None` for plain serial paths.
pub(crate) fn parse_net_spec(s: &str) -> Option<NetSpec> {
    let (scheme, rest) = s.split_once(':')?;
    let rest = rest.trim_start_matches('/');
    let addr = if rest.contains(':') {
        rest.to_string()
    } else if rest.is_empty() {
        return None;
    } else {
        format!("{rest}:14550")
    };
    match scheme {
        "tcp" => Some(NetSpec::Tcp(addr)),
        // The UDP connect/bind variants (udp/udpout/udpin) all resolve to one
        // path here: the router connects its socket to the configured peer.
        "udp" | "udpout" | "udpin" => Some(NetSpec::Udp(addr)),
        _ => None,
    }
}

/// Open at `baud` and listen for an FC HEARTBEAT within [`PROBE_WINDOW`], also
/// counting MSP frame starts so a board emitting MSP (not MAVLink) is detected
/// and the sweep can stop early. Returns [`ProbeOutcome::Heartbeat`] on the first
/// decoded HEARTBEAT, [`ProbeOutcome::Msp`] once at least two MSP frame starts
/// are seen with no HEARTBEAT, and [`ProbeOutcome::None`] when the window expires
/// with neither.
pub(crate) async fn probe_baud(port: &str, baud: u32) -> ProbeOutcome {
    let Some(mut stream) = open_serial(port, baud) else {
        return ProbeOutcome::None;
    };
    let deadline = tokio::time::Instant::now() + PROBE_WINDOW;
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let mut msp_starts: usize = 0;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return ProbeOutcome::None;
        }
        match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => return ProbeOutcome::None,
            Ok(Ok(n)) => {
                msp_starts += count_msp_frame_starts(&chunk[..n]);
                buf.extend_from_slice(&chunk[..n]);
                for frame in extract_frames(&mut buf) {
                    if let Ok((_, MavMessage::HEARTBEAT(_))) = mavlink::parse_any(&frame) {
                        return ProbeOutcome::Heartbeat;
                    }
                }
                // No MAVLink HEARTBEAT here but a clear MSP stream: stop probing,
                // no other baud will produce a HEARTBEAT from an MSP FC.
                if msp_starts >= 2 {
                    return ProbeOutcome::Msp;
                }
            }
            Ok(Err(_)) => return ProbeOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests;
