//! ADOS time for the agent's services.
//!
//! The clock itself ([`Clock`], [`SimFeed`], the `simclock.v1` wire) lives in
//! `ados_protocol::simclock`, so plugins reach it through the SDK. This crate
//! adds what only the agent does: picking a service's clock from the node
//! config ([`from_config`]), the UDP port each service follows the simulator
//! on ([`FeedPeer`]), the local relay plugins subscribe to ([`relay`]) and,
//! with `simulation.clock_mode: lockstep`, the barrier that acknowledges each
//! of the simulator's grants once every participant is done ([`barrier`],
//! [`participant`]).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Instant;

use ados_config::simulation::{ClockMode, SimulationGate};
#[cfg(unix)]
use ados_protocol::ipc::supervise::{bind_until, serve_supervised, ACCEPT_ERROR_BACKOFF};
#[cfg(unix)]
use ados_protocol::shutdown::Shutdown;
#[cfg(unix)]
use tokio::io::AsyncReadExt;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(unix)]
use tokio::sync::mpsc;

pub mod barrier;
mod instant;

pub use instant::{unix_epoch_ms, InstantClock};

pub use ados_protocol::simclock::{
    steady, wire, Clock, Interval, Participant, SimFeed, SimInstant, WallInstant, CLOCK_FEED_ENV,
    PARTICIPANTS_SOCKET, STALE_AFTER,
};

/// The UDP port the sim-clock feed is received on when `clock_feed` is unset.
pub const DEFAULT_FEED_PORT: u16 = 14650;

/// Which agent process receives the simulator's feed. Each binds its own
/// port, offset from `simulation.clock_feed`; the simulator sends every tick
/// to each peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedPeer {
    /// The pilot, on `clock_feed` itself.
    Pilot,
    /// The log store, on `clock_feed` + 1.
    Logd,
    /// The plugin relay ([`relay`]), on `clock_feed` + 2. Under lockstep the
    /// relay is also the barrier, answering each grant from this port.
    Plugins,
    /// The MAVLink router's control lanes, on `clock_feed` + 3.
    Router,
    /// The swarm bus (beacon, publish and neighbour-prune timers), on
    /// `clock_feed` + 4.
    Swarmbus,
}

impl FeedPeer {
    pub fn addr(self, base: SocketAddr) -> SocketAddr {
        let off = match self {
            FeedPeer::Pilot => 0,
            FeedPeer::Logd => 1,
            FeedPeer::Plugins => 2,
            FeedPeer::Router => 3,
            FeedPeer::Swarmbus => 4,
        };
        SocketAddr::new(base.ip(), base.port().wrapping_add(off))
    }
}

/// The feed base address: `simulation.clock_feed`, else loopback
/// [`DEFAULT_FEED_PORT`].
pub fn feed_base(gate: &SimulationGate) -> SocketAddr {
    gate.clock_feed
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], DEFAULT_FEED_PORT)))
}

/// A service's clock: sim time only when `simulation.enabled` and
/// `simulation.clock: sim`, binding `peer`'s feed port (needs a Tokio
/// runtime); wall otherwise.
pub fn from_config(gate: &SimulationGate, peer: FeedPeer) -> std::io::Result<Clock> {
    if !gate.sim_clock() {
        return Ok(Clock::wall());
    }
    Ok(Clock::Sim(SimFeed::listen(peer.addr(feed_base(gate)))?))
}

/// The UDP address the plugin relay takes the simulator's ticks on: `None`
/// unless the node runs on the simulator's clock.
pub fn plugin_feed(gate: &SimulationGate) -> Option<SocketAddr> {
    gate.sim_clock()
        .then(|| FeedPeer::Plugins.addr(feed_base(gate)))
}

/// The relay's socket under the agent run dir (`ADOS_CLOCK_FEED`). It sits
/// in a directory of its own so the plugin host can bind that directory into
/// a plugin's sandbox before the socket exists.
pub fn relay_socket(run_dir: &Path) -> PathBuf {
    run_dir.join("simclock").join("relay.sock")
}

/// The lockstep barrier's participants socket, beside the relay's (inside
/// the same sandbox bind).
pub fn participants_socket(run_dir: &Path) -> PathBuf {
    ados_protocol::simclock::participants_socket_beside(&relay_socket(run_dir))
}

/// The participants socket when the node runs on the simulator's clock in
/// lockstep (`simulation.clock_mode: lockstep`); `None` otherwise.
pub fn lockstep_socket(gate: &SimulationGate, run_dir: &Path) -> Option<PathBuf> {
    (gate.sim_clock() && gate.clock_mode == ClockMode::Lockstep)
        .then(|| participants_socket(run_dir))
}

/// Register one lane with the barrier at `socket` (from
/// [`lockstep_socket`]): `None` off lockstep. Needs a Tokio runtime.
pub fn participant(socket: Option<&Path>) -> Option<Participant> {
    socket.map(|p| Participant::connect(p.to_path_buf()))
}

/// A steady wall-time ticker (missed ticks skipped), for work that must go
/// on while sim time is held: a lockstep lane reporting its start readiness
/// ([`Participant::gate`]), which the simulator holds its start for.
pub fn steady_interval(period: std::time::Duration) -> tokio::time::Interval {
    let mut iv = tokio::time::interval(period);
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    iv
}

/// A clock that follows the plugin relay under `run_dir` on a node running
/// on the simulator's clock, wall otherwise (an agent service that ticks with
/// its plugins, such as the plugin host). Needs a Tokio runtime.
pub fn relay_clock(gate: &SimulationGate, run_dir: &Path) -> Clock {
    match plugin_feed(gate) {
        Some(_) => Clock::Sim(SimFeed::follow_relay(relay_socket(run_dir))),
        None => Clock::wall(),
    }
}

/// At most this many followers are relayed to; one past it is refused.
pub const MAX_FOLLOWERS: usize = 64;

/// Bind a Unix stream socket every plugin user may connect to (mode 0666),
/// replacing a stale one.
#[cfg(unix)]
fn bind_open(socket: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(socket);
    let unix = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o666))?;
    Ok(unix)
}

/// One participant's reports (`done_ns` and its flags), `None` when it left.
#[cfg(unix)]
type Report = (u64, Option<wire::Done>);

/// Read one participant's `DONE` frames until it disconnects or sends
/// anything else.
#[cfg(unix)]
async fn read_participant(id: u64, mut s: UnixStream, tx: mpsc::UnboundedSender<Report>) {
    let mut buf = [0u8; wire::DONE_LEN];
    while s.read_exact(&mut buf).await.is_ok() {
        match wire::Done::decode(&buf) {
            Some(d) => {
                if tx.send((id, Some(d))).is_err() {
                    return;
                }
            }
            None => break,
        }
    }
    let _ = tx.send((id, None));
}

/// The plugin relay: takes the simulator's `TICK`s on UDP `listen` and
/// writes each valid one, as its 32 bytes, to every follower connected to
/// the Unix stream socket at `socket` (mode 0666: every plugin user may
/// follow). A follower that cannot take a tick at once is dropped; it
/// reconnects.
///
/// With `participants` (lockstep), the relay is also the barrier
/// ([`barrier::Barrier`]): lanes register on that socket and report `DONE`,
/// and each grant's `ACK` goes back to the tick's sender from `listen`.
///
/// Each socket is supervised on its own ([`serve_supervised`],
/// [`bind_until`]): one that fails to bind, or breaks, is bound again every
/// [`RETRY_INTERVAL`](ados_protocol::ipc::supervise::RETRY_INTERVAL) while the
/// others keep working. Runs until its task is dropped.
#[cfg(unix)]
pub async fn relay(listen: SocketAddr, socket: PathBuf, participants: Option<PathBuf>) {
    // Never fired: the relay lives exactly as long as its task.
    let shutdown = Shutdown::new();
    let lockstep = participants.is_some();
    let (follower_tx, follower_rx) = mpsc::channel::<UnixStream>(MAX_FOLLOWERS);
    let (part_tx, part_rx) = mpsc::channel::<UnixStream>(MAX_FOLLOWERS);
    let followers = serve_supervised(
        "simclock-relay",
        || bind_open(&socket),
        move |s| {
            // Full only under a connect flood; the dropped follower reconnects.
            let _ = follower_tx.try_send(s);
        },
        shutdown.clone(),
    );
    let parts = async {
        match &participants {
            Some(path) => {
                serve_supervised(
                    "simclock-participants",
                    || bind_open(path),
                    move |s| {
                        let _ = part_tx.try_send(s);
                    },
                    shutdown.clone(),
                )
                .await
            }
            None => std::future::pending().await,
        }
    };
    let udp_feed = feed(listen, follower_rx, part_rx, lockstep, &shutdown);
    tokio::join!(followers, parts, udp_feed);
}

/// Hosts without Unix sockets cannot serve the relay's sockets: log it once
/// and hold, as the Unix relay does while a socket keeps failing to bind.
#[cfg(not(unix))]
pub async fn relay(listen: SocketAddr, socket: PathBuf, _participants: Option<PathBuf>) {
    tracing::warn!(
        error = "unix sockets are unavailable on this platform",
        %listen,
        socket = %socket.display(),
        "simclock_relay_unavailable"
    );
    std::future::pending::<()>().await
}

/// The UDP side of the relay: bind `listen` (retried while it fails), then
/// fan each tick out to the followers and run the lockstep barrier over the
/// participants the socket servers hand in.
#[cfg(unix)]
async fn feed(
    listen: SocketAddr,
    mut follower_rx: mpsc::Receiver<UnixStream>,
    mut part_rx: mpsc::Receiver<UnixStream>,
    lockstep: bool,
    shutdown: &Shutdown,
) {
    let mut bind_logged = false;
    let bound = bind_until(
        shutdown,
        || tokio::net::UdpSocket::bind(listen),
        |e| {
            if !bind_logged {
                bind_logged = true;
                tracing::warn!(error = %e, %listen, "simclock_feed_bind_failed");
            }
        },
    )
    .await;
    let Some(udp) = bound else {
        return;
    };
    tracing::info!(%listen, lockstep, "simclock_relay_listening");
    let (report_tx, mut reports) = mpsc::unbounded_channel::<Report>();
    let mut barrier = barrier::Barrier::default();
    let mut followers: Vec<UnixStream> = Vec::new();
    let mut recv_failing = false;
    let mut buf = [0u8; 64];
    loop {
        let release = tokio::select! {
            Some(s) = follower_rx.recv() => {
                if followers.len() < MAX_FOLLOWERS {
                    followers.push(s);
                }
                None
            }
            Some(s) = part_rx.recv() => {
                match barrier.join() {
                    Some(id) => {
                        tracing::info!(id, parts = barrier.parts(), "simclock_participant_joined");
                        tokio::spawn(read_participant(id, s, report_tx.clone()));
                    }
                    None => tracing::warn!("simclock_participants_full"),
                }
                None
            }
            Some((id, report)) = reports.recv() => match report {
                Some(d) => {
                    let before = barrier.flags();
                    let r = barrier.done(id, d.done_ns, d.flags, Instant::now());
                    let after = barrier.flags();
                    if after != before {
                        tracing::info!(id, flags = after, "simclock_start_flags");
                    }
                    r
                }
                None => {
                    let r = barrier.leave(id, Instant::now());
                    tracing::info!(id, parts = barrier.parts(), "simclock_participant_left");
                    r
                }
            },
            r = udp.recv_from(&mut buf) => match r {
                Ok((n, from)) => {
                    recv_failing = false;
                    let d = &buf[..n];
                    match wire::Tick::decode(d) {
                        Some(tick) => {
                            // A whole tick or nothing: a partial write would misframe.
                            followers.retain(|s| matches!(s.try_write(d), Ok(w) if w == d.len()));
                            if lockstep {
                                barrier.tick(&tick, from, Instant::now())
                            } else {
                                None
                            }
                        }
                        None => None,
                    }
                }
                Err(e) => {
                    // The socket stays usable; pause so a persistent error
                    // cannot spin, and log once per run of failures.
                    if !recv_failing {
                        recv_failing = true;
                        tracing::warn!(error = %e, %listen, "simclock_feed_recv_failed");
                    }
                    tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    None
                }
            },
        };
        if let Some((ack, to)) = release {
            if let Err(e) = udp.send_to(&ack.encode(), to).await {
                tracing::warn!(error = %e, %to, "simclock_ack_send_failed");
            }
        }
    }
}

#[cfg(test)]
mod tests;
