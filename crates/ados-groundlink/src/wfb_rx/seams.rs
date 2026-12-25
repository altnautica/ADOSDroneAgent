//! Shared receive-plane seams: the valid-decode counter, the production channel
//! setter + monotonic clock, the data-RX process handle the watchdog polls, and
//! the live-channel read.
//!
//! These implement the watchdog's and the acquirer's injected seams so the run
//! loop can wire one shared counter / clock / process handle across the stats
//! reader, the watchdog, and the acquirer.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::acquire::{ChannelSetter, ValidPacketCounter};
use crate::watchdog::{Clock, RxProcess};
use ados_proc::GroupChild;

/// The cumulative valid-decode packet counter the stats reader updates and the
/// watchdog/acquirer read. Implements both the watchdog's and the acquirer's
/// counter seams.
#[derive(Debug, Default, Clone)]
pub struct SharedValidCounter {
    inner: Arc<AtomicI64>,
}

impl SharedValidCounter {
    pub fn new() -> Self {
        Self::default()
    }
    /// Add this interval's valid-decode count (the per-interval `packets_received`).
    pub fn add(&self, n: i64) {
        if n > 0 {
            self.inner.fetch_add(n, Ordering::SeqCst);
        }
    }
    pub fn get(&self) -> i64 {
        self.inner.load(Ordering::SeqCst)
    }
}

impl ValidPacketCounter for SharedValidCounter {
    fn valid_packets(&self) -> i64 {
        self.get()
    }
}

/// Per-call ceiling on `iw set channel`.
///
/// The RTL drivers this receiver runs on can wedge mid-retune — recovering from
/// exactly that is why `rtl_modprobe` exists — and an unbounded spawn makes a
/// wedged `iw` permanent: the future never resolves, so the valid-packet
/// watchdog's [`ChannelAcquirer`](crate::acquire::ChannelAcquirer) sweep and
/// `HopFollower::follow_at_epoch` both park forever on it. That leaves the
/// ground station unable to retune to the channel the drone hopped to, with no
/// exit signal and (until the sibling watchdog pinger lands) no systemd
/// restart — recovery needed a power cycle or SSH.
///
/// Matches the drone-side `ados_radio::bringup::SET_CHANNEL_TIMEOUT`: the same
/// command against the same driver family, so the two halves of a coordinated
/// hop give up on the same budget.
const SET_CHANNEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Real channel setter: `iw <iface> set channel <n>` over the monitor interface
/// (the GS-side async sibling of the hop listener's channel set). Returns true
/// when `iw` reports success; a timeout returns false so the acquirer advances
/// to the next candidate channel instead of stalling on this one.
#[derive(Debug, Default)]
pub struct IwChannelSetter;

impl ChannelSetter for IwChannelSetter {
    fn set_channel<'a>(
        &'a self,
        interface: &'a str,
        channel: u8,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let iface = interface.to_string();
        Box::pin(async move {
            let cmd = ados_proc::Cmd::new("iw").args([
                iface.as_str(),
                "set",
                "channel",
                channel.to_string().as_str(),
            ]);
            run_retune_bounded(cmd, channel, SET_CHANNEL_TIMEOUT).await
        })
    }

    fn live_channel<'a>(
        &'a self,
        interface: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<u8>> + Send + 'a>> {
        Box::pin(live_channel(interface))
    }
}

/// The WFB interfaces of the running receive plane, transmit adapter first. The
/// receive loop writes it once the adapters are resolved; the channel setters,
/// the hop follower and the shutdown restore read it. Empty until resolved.
pub type RadioGroup = Arc<Mutex<Vec<String>>>;

/// A channel setter that keeps every adapter of the receive group on one
/// channel. A diversity receiver whose adapters sit on different channels
/// combines nothing, so every retune (the acquirer sweep, a coordinated hop
/// follow, a revert) lands on the requested interface and then on each other
/// group member. The verdict is the requested interface's: the others are
/// best-effort and logged, so one wedged receive-only adapter cannot fail a
/// hop the transmit adapter completed.
pub struct GroupChannelSetter {
    inner: Arc<dyn ChannelSetter>,
    group: RadioGroup,
}

impl GroupChannelSetter {
    pub fn new(inner: Arc<dyn ChannelSetter>, group: RadioGroup) -> Self {
        Self { inner, group }
    }
}

impl ChannelSetter for GroupChannelSetter {
    fn set_channel<'a>(
        &'a self,
        interface: &'a str,
        channel: u8,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let ok = self.inner.set_channel(interface, channel).await;
            let others: Vec<String> = self
                .group
                .lock()
                .await
                .iter()
                .filter(|i| i.as_str() != interface)
                .cloned()
                .collect();
            for other in others {
                if !self.inner.set_channel(&other, channel).await {
                    tracing::warn!(interface = %other, channel, "ground_group_retune_failed");
                }
            }
            ok
        })
    }

    /// The requested interface's channel: the group follows it.
    fn live_channel<'a>(
        &'a self,
        interface: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<u8>> + Send + 'a>> {
        self.inner.live_channel(interface)
    }
}

/// Run one retune command under `budget`, reporting success only on exit 0.
///
/// Takes the built command rather than the program name so the bound itself is
/// exercisable: a test hands it a command that never exits and asserts the false
/// verdict, which is the whole point of the seam — `iw` is absent on a dev host
/// and a real driver wedge cannot be staged on demand.
async fn run_retune_bounded(cmd: ados_proc::Cmd, channel: u8, budget: std::time::Duration) -> bool {
    // The runner kills the command at the deadline: a wedged `iw` left running
    // would leak one per sweep step until the process table fills.
    match cmd.run(budget).await {
        ados_proc::RunOutcome::Exited { code: Some(0), .. } => true,
        ados_proc::RunOutcome::Exited { stderr, .. } => {
            tracing::warn!(
                channel,
                stderr = %stderr.trim(),
                "acquire_set_channel_failed"
            );
            false
        }
        ados_proc::RunOutcome::SpawnFailed(e) | ados_proc::RunOutcome::WaitFailed(e) => {
            tracing::warn!(channel, error = %e, "acquire_set_channel_error");
            false
        }
        ados_proc::RunOutcome::TimedOut => {
            tracing::warn!(
                channel,
                timeout_s = budget.as_secs(),
                "acquire_set_channel_timeout"
            );
            false
        }
    }
}

/// Per-call ceiling on the live-channel `iw info` read so a hung `iw` (driver
/// wedged) cannot stall the stats loop.
const LIVE_CHANNEL_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Read the interface's LIVE channel from `iw <iface> info`, or `None` when `iw`
/// cannot be run or its output carries no channel. The acquirer sweep can land
/// the netdev on a different channel than the configured/operating one, so the
/// sidecar reads the live value rather than reporting the configured channel.
pub(super) async fn live_channel(iface: &str) -> Option<u8> {
    // The runner kills the command the timeout abandons. Without that a wedged
    // driver leaks one `iw` per stats tick, which on a 1 Hz loop is thousands
    // per hour on a node whose radio is already in trouble.
    let out = ados_proc::run::run("iw", &[iface, "info"], &[], LIVE_CHANNEL_READ_TIMEOUT).await;
    match out {
        ados_proc::RunOutcome::Exited { stdout, .. } => parse_iface_channel(&stdout),
        _ => None,
    }
}

/// Parse the `channel <N>` token out of an `iw <iface> info` body. The line
/// reads e.g. `\tchannel 149 (5745 MHz), width: 20 MHz, …`; the first integer
/// after the `channel` keyword is the channel number. Pure helper, symmetric
/// with the drone-side parser.
fn parse_iface_channel(info: &str) -> Option<u8> {
    for line in info.lines() {
        let mut toks = line.split_whitespace();
        while let Some(tok) = toks.next() {
            if tok == "channel" {
                if let Some(n) = toks.next() {
                    if let Ok(ch) = n.parse::<u8>() {
                        return Some(ch);
                    }
                }
            }
        }
    }
    None
}

/// Monotonic system clock (the production `Clock` seam).
#[derive(Debug, Default)]
pub struct SystemClock {
    epoch: std::sync::OnceLock<std::time::Instant>,
}

impl Clock for SystemClock {
    fn monotonic(&self) -> f64 {
        let start = self.epoch.get_or_init(std::time::Instant::now);
        start.elapsed().as_secs_f64()
    }
}

/// One slot's video receiver, shared between its supervisor and the watchdogs.
///
/// A receiver that dies is replaced in place, so to the watchdogs
/// ([`RxProcess`]) it keeps running until it is ended for good: by a watchdog's
/// [`terminate`](RxProcess::terminate), or by the supervisor when it cannot be
/// kept up.
pub struct DataRxHandle {
    /// `None` between a death or a kill and the replacement.
    proc: std::sync::Mutex<Option<GroupChild>>,
    ended: AtomicBool,
    terminated: AtomicU32,
}

impl DataRxHandle {
    pub fn new(proc: GroupChild) -> Arc<Self> {
        Arc::new(Self {
            proc: std::sync::Mutex::new(Some(proc)),
            ended: AtomicBool::new(false),
            terminated: AtomicU32::new(0),
        })
    }

    fn child(&self) -> std::sync::MutexGuard<'_, Option<GroupChild>> {
        self.proc.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the current process is alive.
    pub(super) fn child_running(&self) -> bool {
        self.child().as_mut().is_some_and(GroupChild::is_running)
    }

    /// Take over a new process; it is stopped at once when the receiver was
    /// ended meanwhile.
    pub(super) fn replace(&self, proc: GroupChild) {
        let mut child = self.child();
        if !self.ended.load(Ordering::SeqCst) {
            *child = Some(proc);
        }
    }

    /// Kill the current process. Dropping the child kills its whole process
    /// group.
    pub(super) fn kill_child(&self) {
        self.child().take();
    }

    /// Stop for good: the process, and what stands on it.
    pub(super) fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.kill_child();
    }

    pub(super) fn pid(&self) -> Option<u32> {
        self.child().as_ref()?.pid()
    }
}

impl RxProcess for DataRxHandle {
    fn is_running(&self) -> bool {
        !self.ended.load(Ordering::SeqCst)
    }
    fn terminate(&self) {
        self.terminated.fetch_add(1, Ordering::SeqCst);
        self.end();
    }
    fn terminate_count(&self) -> u32 {
        self.terminated.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests;
