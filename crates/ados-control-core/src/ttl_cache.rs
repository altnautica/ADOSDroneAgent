//! A single-flight TTL cache for one value.

use std::future::Future;
use std::time::{Duration, Instant};

/// One cached value. The lock is held across the computation, so concurrent
/// callers on a cold or expired slot wait for the one computation in flight
/// instead of starting their own.
pub struct TtlCache<T> {
    slot: tokio::sync::Mutex<Option<(Instant, T)>>,
}

impl<T: Clone> TtlCache<T> {
    pub const fn new() -> Self {
        Self {
            slot: tokio::sync::Mutex::const_new(None),
        }
    }

    /// The cached value when it is younger than `ttl`, else the result of
    /// `compute`, stored for the next caller.
    pub async fn get_or_compute<F, Fut>(&self, ttl: Duration, compute: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let mut slot = self.slot.lock().await;
        if let Some((at, value)) = slot.as_ref() {
            if at.elapsed() < ttl {
                return value.clone();
            }
        }
        let value = compute().await;
        *slot = Some((Instant::now(), value.clone()));
        value
    }
}

impl<T: Clone> Default for TtlCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn concurrent_callers_share_one_computation_until_it_expires() {
        let cache = TtlCache::new();
        let calls = AtomicUsize::new(0);
        let probe = || async { calls.fetch_add(1, Ordering::SeqCst) };
        let ttl = Duration::from_secs(60);
        let (a, b) = tokio::join!(
            cache.get_or_compute(ttl, probe),
            cache.get_or_compute(ttl, probe),
        );
        assert_eq!((a, b), (0, 0));
        assert_eq!(cache.get_or_compute(Duration::ZERO, probe).await, 1);
    }
}
