//! Publishes the decoded radio video onto the ground media server.
//!
//! The socket the receive plane delivers to is bound for the whole service
//! life, so nothing is missed while mediamtx restarts or between two spells of
//! video. A publishing session exists only while packets arrive: the first
//! packet opens it and is itself published, and a quiet spell of
//! [`IDLE_AFTER`] closes it, so a ready path means video is flowing.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::shutdown::Shutdown;
use tokio::net::UdpSocket;
use tokio::time::Instant;

use super::rtsp::RtspPublisher;

/// How long without a packet before the publication ends. Shorter than
/// mediamtx's own read timeout (10 s), and long enough that a brief fade does
/// not drop the viewers.
pub const IDLE_AFTER: Duration = Duration::from_secs(8);
/// Fixed wait between attempts to open a session, and to bind the socket.
pub const RETRY_AFTER: Duration = Duration::from_millis(500);
/// The largest UDP datagram.
const MAX_DATAGRAM: usize = 65_535;

/// Where the video arrives and where it is published.
#[derive(Debug, Clone)]
pub struct Ingest {
    pub listen: SocketAddr,
    pub rtsp: SocketAddr,
    pub path: &'static str,
    pub idle_after: Duration,
    pub retry_after: Duration,
}

/// Packets the radio has delivered to the ingest since the service started.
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

impl Ingest {
    /// Run until `shutdown`, retrying a failed bind for as long as it takes.
    pub async fn run(self, delivered: DeliveredPackets, shutdown: Shutdown) {
        let mut reported = false;
        while !shutdown.is_fired() {
            match UdpSocket::bind(self.listen).await {
                Ok(sock) => {
                    crate::fanout::set_recv_buffer(&sock);
                    tokio::select! {
                        _ = self.publish(&sock, &delivered) => {}
                        _ = shutdown.wait() => {}
                    }
                    return;
                }
                Err(e) if !reported => {
                    tracing::error!(error = %e, listen = %self.listen, "ground_video_ingest_bind_failed");
                    reported = true;
                }
                Err(_) => {}
            }
            tokio::select! {
                _ = tokio::time::sleep(self.retry_after) => {}
                _ = shutdown.wait() => {}
            }
        }
    }

    /// Forward every packet of `sock`, opening and closing sessions as video
    /// starts and stops. Never returns.
    async fn publish(&self, sock: &UdpSocket, delivered: &DeliveredPackets) {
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
                            tracing::warn!(error = %e, "ground_video_ingest_recv_failed");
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
                        match RtspPublisher::connect(self.rtsp, self.path).await {
                            Ok(opened) => {
                                tracing::info!(path = self.path, "ground_video_publishing");
                                session = Some(opened);
                                failing = false;
                                // The time spent opening is not a quiet spell.
                                last_packet = Instant::now();
                            }
                            Err(e) => {
                                if !failing {
                                    tracing::warn!(error = %e, "ground_video_publish_failed");
                                    failing = true;
                                }
                                next_attempt = Instant::now() + self.retry_after;
                            }
                        }
                    }
                    if let Some(open) = session.as_mut() {
                        if let Err(e) = open.send(&buf[..len]).await {
                            tracing::warn!(error = %e, "ground_video_session_lost");
                            session = None;
                            next_attempt = Instant::now() + self.retry_after;
                        }
                    }
                }
                _ = closed(&mut session) => {
                    tracing::warn!("ground_video_session_closed_by_server");
                    session = None;
                    next_attempt = Instant::now() + self.retry_after;
                }
                _ = tokio::time::sleep_until(last_packet + self.idle_after), if session.is_some() => {
                    tracing::info!("ground_video_idle");
                    session = None;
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
