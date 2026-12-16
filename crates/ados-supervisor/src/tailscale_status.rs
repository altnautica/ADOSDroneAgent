//! Publishes Tailscale's state on this node to the `tailscale-status` sidecar
//! every ten seconds, so every surface (the control API, the terminal UI, the
//! display, the transport edges' tailnet trust) reads one current answer
//! without running the CLI itself. On a node without Tailscale the sidecar
//! says so (`installed: false`), which is a valid, cheap state to publish.

use std::time::Duration;

use tokio::sync::watch;

/// How often the sidecar is rewritten.
const PUBLISH_INTERVAL: Duration = Duration::from_secs(10);

/// Rewrite the sidecar on [`PUBLISH_INTERVAL`] until shutdown.
pub async fn run(shutdown: watch::Receiver<bool>) {
    let mut shutdown = shutdown;
    let path = ados_tailscale::sidecar::default_path();
    let mut tick = tokio::time::interval(PUBLISH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                ados_tailscale::sidecar::refresh(&path).await;
            }
            res = shutdown.changed() => {
                if res.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}
