//! Bind-tunnel interface helpers.
//!
//! Two thin wrappers over the kernel:
//!   - [`wait_for_iface`] polls `ip -4 addr show dev <iface>` until the L3 bind
//!     tunnel TUN device the wfb-ng bind profile creates has an address.
//!   - [`read_rx_packets_counter`] reads
//!     `/sys/class/net/<iface>/statistics/rx_packets`. A monotonic increment
//!     proves the peer transmitted a frame that passed FEC + decryption inside
//!     `wfb_rx` and was handed to the TUN device — a kernel integer immune to
//!     wfb-ng log-format churn (trust `/sys/class/net` counters).

use std::path::Path;
use std::time::Duration;

use tokio::time::{sleep, Instant};

/// Poll `ip -4 addr show dev <iface>` every [`super::TUNNEL_POLL_INTERVAL`] until it
/// exits 0 (the tunnel iface exists with an inet addr) or `timeout` elapses. Each
/// probe is bounded by the time left, so a hung `ip` is killed at the deadline.
pub async fn wait_for_iface(iface: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        let outcome =
            ados_proc::run::run("ip", &["-4", "addr", "show", "dev", iface], &[], left).await;
        if outcome.success() {
            return true;
        }
        if outcome == ados_proc::run::RunOutcome::TimedOut {
            tracing::warn!(
                command = "ip -4 addr show",
                iface,
                "bind_iface_probe_timed_out"
            );
        }
        sleep(super::TUNNEL_POLL_INTERVAL).await;
    }
    false
}

/// Read `/sys/class/net/<iface>/statistics/rx_packets` as a counter. `None` if the
/// iface is absent / torn down / the value is unparseable — the caller treats "no
/// signal" and "iface missing" uniformly.
pub fn read_rx_packets_counter(iface: &str) -> Option<u64> {
    let path = format!("/sys/class/net/{iface}/statistics/rx_packets");
    std::fs::read_to_string(Path::new(&path))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
}

#[cfg(test)]
mod tests;
