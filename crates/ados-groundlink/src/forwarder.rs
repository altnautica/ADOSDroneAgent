//! `wfb_rx` in forwarder mode: capture one drone's video frames off the air
//! and send them, still encrypted, to an aggregator over UDP.
//!
//! The relay role forwards to the receiver node over the mesh. The receiver
//! forwards its own radio to its aggregator over loopback, because an
//! aggregator (`wfb_rx -a`) reads its UDP port and never opens an interface.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use ados_proc::{GroupChild, StdoutMode};

/// How long a forwarder must stay up before it counts as forwarding. One that
/// was given an interface or an option it cannot use exits at once.
pub const SETTLE: Duration = Duration::from_secs(2);
/// Graceful-shutdown wait between SIGTERM and SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// The `wfb_rx` forwarder options, then every interface to capture on.
///
/// `-f` takes no value: the destination is `-c` and `-u`. `link_id` is the
/// transmitting drone's (`link_id(fleet_id, slot)`), without which the forwarder
/// sits on link id 0, where no drone transmits. A forwarder decrypts nothing,
/// so it takes no key and no epoch floor.
pub fn forward_args(ifaces: &[String], dest: Ipv4Addr, port: u16, link_id: u32) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-f".into(),
        "-c".into(),
        dest.to_string(),
        "-u".into(),
        port.to_string(),
        "-p".into(),
        "0".into(),
        "-i".into(),
        link_id.to_string(),
    ];
    args.extend(ifaces.iter().cloned());
    args
}

/// What a started forwarder is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwarderState {
    /// Started, not up long enough to say it works.
    Settling,
    Up,
    Exited,
}

pub fn judge(running: bool, since_start: Duration) -> ForwarderState {
    if !running {
        ForwarderState::Exited
    } else if since_start < SETTLE {
        ForwarderState::Settling
    } else {
        ForwarderState::Up
    }
}

/// A running forwarder in its own process group.
pub struct Forwarder {
    proc: GroupChild,
    started_at: Instant,
}

impl Forwarder {
    /// Start forwarding. A forwarder prints no stats; its stderr goes to `log`.
    pub fn start(
        ifaces: &[String],
        dest: Ipv4Addr,
        port: u16,
        link_id: u32,
        log: &str,
    ) -> std::io::Result<Self> {
        let args = forward_args(ifaces, dest, port, link_id);
        Ok(Self {
            proc: crate::wfb_rx::spawn_wfb("wfb_rx", &args, StdoutMode::Null, Some(log))?,
            started_at: Instant::now(),
        })
    }

    pub fn state(&mut self, now: Instant) -> ForwarderState {
        judge(
            self.proc.is_running(),
            now.saturating_duration_since(self.started_at),
        )
    }

    pub async fn stop(mut self) {
        self.proc.terminate(STOP_GRACE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forwarder_counts_as_up_only_after_it_survived_its_start() {
        let early = SETTLE - Duration::from_millis(1);
        assert_eq!(judge(true, early), ForwarderState::Settling);
        assert_eq!(judge(true, SETTLE), ForwarderState::Up);
        assert_eq!(judge(false, early), ForwarderState::Exited);
        assert_eq!(judge(false, SETTLE), ForwarderState::Exited);
    }
}
