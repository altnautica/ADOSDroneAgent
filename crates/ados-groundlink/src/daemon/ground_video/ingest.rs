//! Publishes the decoded radio video of every fleet slot onto the ground media
//! server, each on its own path.
//!
//! A slot's receiver hands its video to one loopback port whatever radio group
//! the drone is on ([`video_rx_port`]), so a drone that changes group keeps its
//! path and its viewers. [`Ingests`] holds one [`Ingest`] per registered slot.
//!
//! The port is bound for as long as the slot is registered, so nothing is missed
//! while mediamtx restarts or between two spells of video. That is all a silent
//! slot has: the buffer and the publishing session exist only while packets
//! arrive. The first packet opens the session and is itself published, and a
//! quiet spell of [`IDLE_AFTER`] closes it, so a ready path means video is
//! flowing.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ados_link_model::fleet_members::rtl_path;
use ados_video::mediamtx::DEFAULT_RTSP_PORT;
use tokio::net::UdpSocket;
use tokio::task::AbortHandle;
use tokio::time::Instant;

use super::rtsp::RtspPublisher;
use crate::wfb_rx::video_rx_port;

/// How long without a packet before the publication ends. Shorter than
/// mediamtx's own read timeout (10 s), and long enough that a brief fade does
/// not drop the viewers.
pub const IDLE_AFTER: Duration = Duration::from_secs(8);
/// Fixed wait between attempts to open a session, and to bind the socket.
pub const RETRY_AFTER: Duration = Duration::from_millis(500);
/// The largest UDP datagram.
const MAX_DATAGRAM: usize = 65_535;
/// What each socket asks the kernel to hold for it. The default of some 208 KB
/// drops packets as soon as mediamtx is slow to take one, below anything that
/// could count them.
const SOCKET_BUFFER: usize = 4 * 1024 * 1024;

/// Where one drone's video arrives and where it is published.
#[derive(Debug, Clone)]
pub struct Ingest {
    pub listen: SocketAddr,
    pub rtsp: SocketAddr,
    pub path: String,
    pub idle_after: Duration,
    pub retry_after: Duration,
}

/// Packets the radio has delivered to the ingests since the service started.
/// The media watchdog compares it with what mediamtx took in.
#[derive(Debug, Clone, Default)]
pub struct DeliveredPackets(Arc<AtomicU64>);

impl DeliveredPackets {
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn add(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// The ingest of every registered slot. Dropping it ends them all.
#[derive(Debug, Default)]
pub struct Ingests {
    running: BTreeMap<u8, AbortHandle>,
    delivered: DeliveredPackets,
}

impl Ingests {
    pub fn new(delivered: DeliveredPackets) -> Self {
        Self {
            running: BTreeMap::new(),
            delivered,
        }
    }

    /// Listen for exactly the slots in `registered`. One that stays is not
    /// touched.
    pub fn follow(&mut self, registered: &BTreeSet<u8>) {
        self.running.retain(|slot, task| {
            let keep = registered.contains(slot);
            if !keep {
                task.abort();
            }
            keep
        });
        for &slot in registered {
            let delivered = &self.delivered;
            self.running.entry(slot).or_insert_with(|| {
                let ingest = Ingest {
                    listen: (Ipv4Addr::LOCALHOST, video_rx_port(slot)).into(),
                    rtsp: (Ipv4Addr::LOCALHOST, DEFAULT_RTSP_PORT).into(),
                    path: rtl_path(slot),
                    idle_after: IDLE_AFTER,
                    retry_after: RETRY_AFTER,
                };
                tokio::spawn(ingest.run(delivered.clone())).abort_handle()
            });
        }
    }
}

impl Drop for Ingests {
    fn drop(&mut self) {
        for task in self.running.values() {
            task.abort();
        }
    }
}

impl Ingest {
    /// Run until aborted, retrying a failed bind for as long as it takes.
    pub async fn run(self, delivered: DeliveredPackets) {
        let mut reported = false;
        let sock = loop {
            match UdpSocket::bind(self.listen).await {
                Ok(sock) => break sock,
                Err(e) if !reported => {
                    tracing::error!(error = %e, listen = %self.listen, "ground_video_ingest_bind_failed");
                    reported = true;
                }
                Err(_) => {}
            }
            tokio::time::sleep(self.retry_after).await;
        };
        // A small buffer still beats no video.
        if let Err(e) = socket2::SockRef::from(&sock).set_recv_buffer_size(SOCKET_BUFFER) {
            tracing::warn!(error = %e, listen = %self.listen, "ground_video_ingest_buffer_refused");
        }
        loop {
            match sock.readable().await {
                Ok(()) => self.spell(&sock, &delivered).await,
                Err(e) => {
                    tracing::warn!(error = %e, path = %self.path, "ground_video_ingest_recv_failed");
                    tokio::time::sleep(self.retry_after).await;
                }
            }
        }
    }

    /// Forward every packet of `sock` for as long as they keep coming.
    async fn spell(&self, sock: &UdpSocket, delivered: &DeliveredPackets) {
        let path = self.path.as_str();
        let mut buf = vec![0u8; MAX_DATAGRAM];
        let mut session: Option<RtspPublisher> = None;
        let mut last_packet = Instant::now();
        let mut next_attempt = last_packet;
        // One warning per run of failures.
        let mut failing = false;
        loop {
            tokio::select! {
                got = sock.recv(&mut buf) => {
                    let len = match got {
                        Ok(len) => len,
                        Err(e) => {
                            tracing::warn!(error = %e, path, "ground_video_ingest_recv_failed");
                            tokio::time::sleep(self.retry_after).await;
                            continue;
                        }
                    };
                    if len == 0 {
                        continue;
                    }
                    delivered.add();
                    last_packet = Instant::now();
                    if session.is_none() && last_packet >= next_attempt {
                        match RtspPublisher::connect(self.rtsp, path).await {
                            Ok(opened) => {
                                tracing::info!(path, "ground_video_publishing");
                                session = Some(opened);
                                failing = false;
                                // The time spent opening is not a quiet spell.
                                last_packet = Instant::now();
                            }
                            Err(e) => {
                                if !failing {
                                    tracing::warn!(error = %e, path, "ground_video_publish_failed");
                                    failing = true;
                                }
                                next_attempt = Instant::now() + self.retry_after;
                            }
                        }
                    }
                    if let Some(open) = session.as_mut() {
                        if let Err(e) = open.send(&buf[..len]).await {
                            tracing::warn!(error = %e, path, "ground_video_session_lost");
                            session = None;
                            next_attempt = Instant::now() + self.retry_after;
                        }
                    }
                }
                _ = closed(&mut session) => {
                    tracing::warn!(path, "ground_video_session_closed_by_server");
                    session = None;
                    next_attempt = Instant::now() + self.retry_after;
                }
                _ = tokio::time::sleep_until(last_packet + self.idle_after) => {
                    tracing::info!(path, "ground_video_idle");
                    return;
                }
            }
        }
    }
}

/// Resolve when the open session has been closed by the server; pend without
/// one.
async fn closed(session: &mut Option<RtspPublisher>) {
    match session {
        Some(open) => open.closed().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
