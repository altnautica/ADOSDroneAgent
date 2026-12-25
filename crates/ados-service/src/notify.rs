//! Readiness and watchdog notifications for a `Type=notify` systemd unit,
//! written straight to `$NOTIFY_SOCKET`. Every call is a no-op where that
//! variable is unset (another init system, a test, a developer's shell).
//!
//! [`LoopWatchdog`] has no timer of its own: the ping leaves from
//! [`LoopWatchdog::beat`], which the loops that do the service's work call once
//! per pass. A process that still exists while one of those loops has stopped
//! therefore stops pinging, and systemd restarts it.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Tell the service manager the service is up.
pub fn ready() {
    notify("READY=1");
}

/// Tell the service manager the service is shutting down.
pub fn stopping() {
    notify("STOPPING=1");
}

/// Feed the unit's watchdog once, for a service whose own loop keeps the pace.
pub fn watchdog() {
    notify("WATCHDOG=1");
}

#[cfg(unix)]
fn notify(message: &str) {
    use std::os::unix::net::UnixDatagram;

    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let sent = UnixDatagram::unbound().and_then(|sock| {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;
            use std::os::unix::ffi::OsStrExt;
            // `@name` is a socket in the abstract namespace.
            if let Some(name) = path.as_bytes().strip_prefix(b"@") {
                let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
                return sock.send_to_addr(message.as_bytes(), &addr);
            }
        }
        sock.send_to(message.as_bytes(), &path)
    });
    if let Err(e) = sent {
        tracing::debug!(error = %e, "service_notify_failed");
    }
}

#[cfg(not(unix))]
fn notify(_message: &str) {}

type Sender = Box<dyn Fn(&str) + Send + Sync>;

struct Inner {
    /// `WatchdogSec=`; a ping leaves at most every quarter of it.
    deadline: Duration,
    /// One bit per loop.
    all: u32,
    send: Sender,
    state: Mutex<State>,
}

struct State {
    /// The loops that have completed a pass since the last ping.
    beaten: u32,
    last_ping: Option<Instant>,
    /// Open [`SlowStage`]s.
    slow: u32,
}

/// The unit's watchdog, fed by the loops themselves. Clones share one state;
/// the default feeds nothing.
#[derive(Clone, Default)]
pub struct LoopWatchdog(Option<Arc<Inner>>);

impl LoopWatchdog {
    /// The watchdog systemd set for this process (`WATCHDOG_USEC`), pinged once
    /// each of `loops` loops has completed a pass. Feeds nothing when the unit
    /// has no `WatchdogSec=`.
    pub fn from_env(loops: u32) -> Self {
        let var = |k| {
            std::env::var(k)
                .ok()
                .and_then(|v: String| v.parse::<u64>().ok())
        };
        if var("WATCHDOG_PID").is_some_and(|pid| pid != u64::from(std::process::id())) {
            return Self::default();
        }
        match var("WATCHDOG_USEC").filter(|us| *us > 0) {
            Some(us) => Self::with_sender(loops, Duration::from_micros(us), Box::new(notify)),
            None => Self::default(),
        }
    }

    fn with_sender(loops: u32, deadline: Duration, send: Sender) -> Self {
        Self(Some(Arc::new(Inner {
            deadline,
            all: 1u32.checked_shl(loops).map_or(u32::MAX, |b| b - 1),
            send,
            state: Mutex::new(State {
                beaten: 0,
                last_ping: None,
                slow: 0,
            }),
        })))
    }

    /// Loop number `index` (from 0) completed a pass. Call it from that loop,
    /// at least every quarter of `WatchdogSec=`.
    pub fn beat(&self, index: u32) {
        self.beat_at(1 << index, Instant::now());
    }

    fn beat_at(&self, loops: u32, now: Instant) {
        let Some(w) = &self.0 else { return };
        let mut s = w.lock();
        s.beaten |= loops;
        let due = s
            .last_ping
            .is_none_or(|t| now.saturating_duration_since(t) >= w.deadline / 4);
        if s.beaten & w.all == w.all && due {
            s.beaten = 0;
            s.last_ping = Some(now);
            (w.send)("WATCHDOG=1");
        }
    }

    /// Await `fut` in a service whose only work is that wait (nothing to run
    /// yet, a pause before a retry), beating for every loop meanwhile.
    pub async fn attend<F: Future>(&self, fut: F) -> F::Output {
        tokio::pin!(fut);
        let every = self
            .0
            .as_ref()
            .map_or(Duration::from_secs(1), |w| w.deadline / 8);
        loop {
            tokio::select! {
                out = &mut fut => return out,
                _ = tokio::time::sleep(every) => self.beat_at(u32::MAX, Instant::now()),
            }
        }
    }

    /// Raise the deadline to `budget` for a stage of the loop that may
    /// legitimately run longer than `WatchdogSec=`, until the guard is dropped.
    /// A stage that outlives its budget is restarted like any other stall.
    #[must_use = "the longer deadline lasts as long as the guard"]
    pub fn slow_stage(&self, budget: Duration) -> SlowStage {
        if let Some(w) = &self.0 {
            let mut s = w.lock();
            s.slow += 1;
            if s.slow == 1 {
                (w.send)(&deadline_message(budget.max(w.deadline)));
            }
        }
        SlowStage(self.clone())
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn deadline_message(deadline: Duration) -> String {
    format!("WATCHDOG=1\nWATCHDOG_USEC={}", deadline.as_micros())
}

/// A stage running on a longer deadline ([`LoopWatchdog::slow_stage`]).
pub struct SlowStage(LoopWatchdog);

impl Drop for SlowStage {
    fn drop(&mut self) {
        if let Some(w) = &self.0 .0 {
            let mut s = w.lock();
            s.slow = s.slow.saturating_sub(1);
            if s.slow == 0 {
                (w.send)(&deadline_message(w.deadline));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Sent = Arc<Mutex<Vec<String>>>;

    fn watchdog(loops: u32, deadline: Duration) -> (LoopWatchdog, Sent) {
        let sent: Sent = Arc::default();
        let log = sent.clone();
        let send = Box::new(move |m: &str| log.lock().unwrap().push(m.to_string()));
        (LoopWatchdog::with_sender(loops, deadline, send), sent)
    }

    fn pings(sent: &Sent) -> usize {
        sent.lock().unwrap().len()
    }

    #[test]
    fn a_ping_needs_a_pass_of_every_loop() {
        let (w, sent) = watchdog(2, Duration::from_secs(10));
        let t0 = Instant::now();
        // The second loop has stopped: the first alone never feeds it.
        for i in 0..100 {
            w.beat_at(1, t0 + Duration::from_secs(i));
        }
        assert_eq!(pings(&sent), 0);
        w.beat_at(2, t0 + Duration::from_secs(100));
        assert_eq!(pings(&sent), 1);
        // And each ping asks every loop again.
        w.beat_at(2, t0 + Duration::from_secs(110));
        assert_eq!(pings(&sent), 1);
        w.beat_at(1, t0 + Duration::from_secs(111));
        assert_eq!(pings(&sent), 2);
    }

    #[test]
    fn a_fast_loop_pings_four_times_per_deadline() {
        let (w, sent) = watchdog(1, Duration::from_secs(10));
        let t0 = Instant::now();
        for i in 0..1000 {
            w.beat_at(1, t0 + Duration::from_millis(20 * i));
        }
        assert_eq!(pings(&sent), 8, "20 s of a 50 Hz loop");
    }

    #[test]
    fn a_slow_stage_raises_the_deadline_and_puts_it_back() {
        let (w, sent) = watchdog(1, Duration::from_secs(10));
        let outer = w.slow_stage(Duration::from_secs(60));
        drop(w.slow_stage(Duration::from_secs(30)));
        assert_eq!(
            *sent.lock().unwrap(),
            ["WATCHDOG=1\nWATCHDOG_USEC=60000000"],
            "a nested stage leaves the outer deadline alone"
        );
        drop(outer);
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            "WATCHDOG=1\nWATCHDOG_USEC=10000000"
        );
    }

    #[tokio::test]
    async fn attending_a_wait_beats_for_every_loop() {
        let (w, sent) = watchdog(3, Duration::from_millis(40));
        w.attend(tokio::time::sleep(Duration::from_millis(100)))
            .await;
        assert!(pings(&sent) >= 1);
    }

    #[test]
    fn the_default_feeds_nothing() {
        let w = LoopWatchdog::default();
        w.beat(0);
        drop(w.slow_stage(Duration::from_secs(1)));
    }
}
