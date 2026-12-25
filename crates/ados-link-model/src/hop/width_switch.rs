//! The data-plane width handshake carried in RadioCaps.
//!
//! The drone leads: it sets the switch-pending flag with the single target
//! width and sends RadioCaps every 100 ms for up to 3 s. The ground follows:
//! it echoes the same flag and width in its own RadioCaps. Both switch at the
//! first 20 ms slot boundary at least 500 ms after the drone heard the echo
//! (the ground counts from its first echo, on the drone's slot clock). With no
//! echo in 3 s the drone clears the flag, stays on the old width and retries
//! later. When the peer's advertisement ages out both ends fall back to the
//! baseline width on their own.
//!
//! The control and aux planes always run the baseline width on the primary
//! channel, so a pair that ever disagrees on the data width still hears each
//! other's RadioCaps and converges on the next round.

use std::time::{Duration, Instant};

use super::caps::{
    width_shared, LocalCaps, RadioCaps, BASELINE_WIDTH_MHZ, CAPS_INTERVAL, CAPS_SWITCH_INTERVAL,
};

/// The drone sends a pending switch for at most this long without an echo.
pub const SWITCH_ECHO_TIMEOUT: Duration = Duration::from_secs(3);
/// The switch fires at least this long after the echo.
pub const SWITCH_LEAD: Duration = Duration::from_millis(500);
/// Slot length the switch instant aligns to.
pub const SWITCH_SLOT_US: u64 = 20_000;
/// After an unanswered switch, the drone waits this long before trying again.
pub const SWITCH_RETRY: Duration = Duration::from_secs(10);

/// The instant of the first slot boundary at least [`SWITCH_LEAD`] after
/// `now`, on a slot clock that reads `clock_us` at `now`.
pub fn switch_instant(now: Instant, clock_us: u64) -> Instant {
    let earliest = clock_us + SWITCH_LEAD.as_micros() as u64;
    let boundary = earliest.div_ceil(SWITCH_SLOT_US) * SWITCH_SLOT_US;
    now + Duration::from_micros(boundary - clock_us)
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    target: u8,
    started: Instant,
    switch_at: Option<Instant>,
}

/// How soon to send the next advertisement after one at `now`. A fixed switch
/// instant ends the wait early, so the switch is made on it.
fn next_wait(pending: Option<Pending>, now: Instant) -> Duration {
    let Some(p) = pending else {
        return CAPS_INTERVAL;
    };
    p.switch_at.map_or(CAPS_SWITCH_INTERVAL, |at| {
        at.saturating_duration_since(now).min(CAPS_SWITCH_INTERVAL)
    })
}

/// The drone's side of the handshake.
#[derive(Debug, Clone)]
pub struct WidthLeader {
    want: u8,
    active: u8,
    pending: Option<Pending>,
    retry_at: Option<Instant>,
}

impl WidthLeader {
    /// Leads toward the configured width `want`, starting on the baseline.
    pub fn new(want: u8) -> Self {
        Self {
            want,
            active: BASELINE_WIDTH_MHZ,
            pending: None,
            retry_at: None,
        }
    }

    /// The data-plane width in force.
    pub fn active(&self) -> u8 {
        self.active
    }

    /// The advertisement to send for `base`.
    pub fn advert(&self, base: RadioCaps) -> RadioCaps {
        match self.pending {
            Some(p) => base.switching_to(p.target),
            None => base,
        }
    }

    /// How long to wait from `now` before the next step.
    pub fn wait(&self, now: Instant) -> Duration {
        next_wait(self.pending, now)
    }

    /// Advance at `now` (slot clock `clock_us`) with the peer's fresh
    /// advertisement. Returns the width to apply when the data plane must
    /// change width now.
    pub fn step(
        &mut self,
        now: Instant,
        clock_us: u64,
        local: &LocalCaps,
        peer: Option<&RadioCaps>,
    ) -> Option<u8> {
        let Some(peer) = peer else {
            self.pending = None;
            return self.set_active(BASELINE_WIDTH_MHZ);
        };
        if let Some(mut p) = self.pending {
            match p.switch_at {
                Some(at) if now >= at => {
                    self.pending = None;
                    return self.set_active(p.target);
                }
                Some(_) => {}
                None if peer.pending_width() == Some(p.target) => {
                    p.switch_at = Some(switch_instant(now, clock_us));
                    self.pending = Some(p);
                }
                None if now.saturating_duration_since(p.started) >= SWITCH_ECHO_TIMEOUT => {
                    tracing::warn!(target_mhz = p.target, "radio.caps.width_switch_unanswered");
                    self.pending = None;
                    self.retry_at = Some(now + SWITCH_RETRY);
                }
                None => {}
            }
            return None;
        }
        let desired = if width_shared(local, peer, self.want) {
            self.want
        } else {
            BASELINE_WIDTH_MHZ
        };
        if desired != self.active && self.retry_at.is_none_or(|t| now >= t) {
            self.retry_at = None;
            self.pending = Some(Pending {
                target: desired,
                started: now,
                switch_at: None,
            });
        }
        None
    }

    fn set_active(&mut self, width: u8) -> Option<u8> {
        (self.active != width).then(|| {
            self.active = width;
            width
        })
    }
}

/// The ground's side of the handshake.
#[derive(Debug, Clone)]
pub struct WidthFollower {
    active: u8,
    echo: Option<Pending>,
}

impl Default for WidthFollower {
    fn default() -> Self {
        Self {
            active: BASELINE_WIDTH_MHZ,
            echo: None,
        }
    }
}

impl WidthFollower {
    /// The data-plane width in force.
    pub fn active(&self) -> u8 {
        self.active
    }

    /// The advertisement to send for `base`: an echo while one is due.
    pub fn advert(&self, base: RadioCaps) -> RadioCaps {
        match self.echo {
            Some(e) => base.switching_to(e.target),
            None => base,
        }
    }

    /// How long to wait from `now` before the next step.
    pub fn wait(&self, now: Instant) -> Duration {
        next_wait(self.echo, now)
    }

    /// Record that an advertisement went out at `now`; the first echo of a
    /// switch fixes its instant on the drone's clock (`peer_clock_us`, the
    /// drone's slot clock estimated at `now`).
    pub fn sent(&mut self, now: Instant, peer_clock_us: u64) {
        if let Some(e) = self.echo.as_mut() {
            if e.switch_at.is_none() {
                e.switch_at = Some(switch_instant(now, peer_clock_us));
            }
        }
    }

    /// Advance at `now` with the drone's fresh advertisement. Returns the
    /// width to apply when the data plane must change width now.
    pub fn step(
        &mut self,
        now: Instant,
        local: &LocalCaps,
        peer: Option<&RadioCaps>,
    ) -> Option<u8> {
        let Some(peer) = peer else {
            self.echo = None;
            return self.set_active(BASELINE_WIDTH_MHZ);
        };
        if let Some(e) = self.echo {
            if e.switch_at.is_some_and(|at| now >= at) {
                self.echo = None;
                return self.set_active(e.target);
            }
            return None;
        }
        if let Some(target) = peer.pending_width() {
            let supported = super::caps::width_bit(target).is_some_and(|b| local.widths & b != 0);
            if supported {
                self.echo = Some(Pending {
                    target,
                    started: now,
                    switch_at: None,
                });
            }
        }
        None
    }

    fn set_active(&mut self, width: u8) -> Option<u8> {
        (self.active != width).then(|| {
            self.active = width;
            width
        })
    }
}

#[cfg(test)]
#[path = "width_switch_tests.rs"]
mod tests;
