//! How long to wait before trying again what did not last.

use std::time::{Duration, Instant};

use super::QUIET_HOLD;

/// The longest wait before the next try. A try that lasted this long held, and
/// the next failure starts from the shortest wait again.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(600);

/// The tries at one thing. Each that fails soon doubles the wait before the next.
#[derive(Debug, Default)]
pub(crate) struct Backoff {
    /// How often in a row a try failed soon.
    failures: u32,
    tried: Option<Instant>,
    until: Option<Instant>,
}

impl Backoff {
    pub(crate) fn tries(&mut self, now: Instant) {
        self.tried = Some(now);
        self.until = None;
    }

    /// What was tried had to be taken back. Within `soon` of the try that counts
    /// as its failure; later, the wait there was is kept.
    pub(crate) fn taken_back(&mut self, now: Instant, soon: Duration) {
        let Some(tried) = self.tried.take() else {
            return;
        };
        let lasted = now.duration_since(tried);
        if lasted < soon {
            self.failures += 1;
        } else if lasted >= MAX_WAIT {
            self.failures = 0;
        }
        let doubled = QUIET_HOLD * 2u32.pow(self.failures.min(5));
        self.until = (self.failures > 0).then(|| now + doubled.min(MAX_WAIT));
    }

    /// Whether the next try has to wait.
    pub(crate) fn holds(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }
}
