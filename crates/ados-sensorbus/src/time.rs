//! Host clock reads shared by every sensor-bus producer.

#[cfg(unix)]
use nix::time::{clock_gettime, ClockId};

/// Host `CLOCK_MONOTONIC`, nanoseconds: the bus timebase, the same clock the
/// frame bus stamps on.
pub use ados_protocol::framebus::mono_ns;

/// Host `CLOCK_REALTIME`, nanoseconds since the Unix epoch.
#[cfg(unix)]
pub fn realtime_ns() -> i64 {
    match clock_gettime(ClockId::CLOCK_REALTIME) {
        Ok(ts) => (ts.tv_sec() as i128 * 1_000_000_000 + ts.tv_nsec() as i128) as i64,
        Err(_) => 0,
    }
}

/// Host wall clock, nanoseconds since the Unix epoch.
#[cfg(not(unix))]
pub fn realtime_ns() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn monotonic_advances() {
        let a = super::mono_ns();
        let b = super::mono_ns();
        assert!(a > 0 && b >= a);
        assert!(super::realtime_ns() > 1_600_000_000_000_000_000);
    }
}
