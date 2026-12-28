//! The fleet's ground transmitters as one unit: started, stopped and measured
//! together.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ados_proc::{GroupChild, StdoutMode};
use ados_radio::session_epoch::KeyEpochs;
use tokio::process::ChildStdout;

use super::radio::Program;
use super::spawn::spawn_program;

/// How long a ground transmitter gets after `SIGTERM` before `SIGKILL`.
const TX_STOP_GRACE: Duration = Duration::from_secs(2);

/// The fleet's two ground transmitters: `tx_control` (`wfb_tx -p 1`, HopAck
/// and presence) and `aux_tx` (`wfb_tx -p 3`, the whole ground→drone uplink).
/// A ground off the default fleet runs a third, `provisional_aux_tx`: the aux
/// uplink keyed to the default fleet's ground `link_id`, the only uplink a
/// drone it paired but has not yet addressed can hear (see
/// [`ados_link_model::config::provisional_fleet`]).
///
/// Stopped and started on their own, without touching a receiver, so the box
/// can stand by while a phone holds the uplink. Built with its arguments
/// resolved, so a start after a stop respawns the same processes, on a new
/// session epoch.
pub struct GroundTx {
    /// The transmitter program of the receive plane's radio backend.
    program: Program,
    control_args: Vec<String>,
    aux_args: Vec<String>,
    /// The provisional aux transmitter's arguments, `None` on the default
    /// fleet.
    provisional_aux_args: Option<Vec<String>>,
    /// Every start claims the epoch its sessions carry.
    epochs: KeyEpochs,
    /// The epoch last claimed, for the group's bookkeeping.
    claimed: Arc<AtomicU64>,
    /// Ends the log file names, so two groups never share one.
    log_suffix: String,
    /// The transmitters while running; dropping them killpg's each.
    running: Option<Running>,
}

/// The running ground transmitters.
struct Running {
    control: GroupChild,
    aux: GroupChild,
    provisional_aux: Option<GroupChild>,
}

/// Each running transmitter's per-second `PKT` stats stream.
pub struct TxStdout {
    pub control: Option<ChildStdout>,
    pub aux: Option<ChildStdout>,
}

impl GroundTx {
    pub fn new(
        program: Program,
        control_args: Vec<String>,
        aux_args: Vec<String>,
        provisional_aux_args: Option<Vec<String>>,
        epochs: KeyEpochs,
    ) -> Self {
        Self {
            program,
            control_args,
            aux_args,
            provisional_aux_args,
            epochs,
            claimed: Arc::default(),
            log_suffix: String::new(),
            running: None,
        }
    }

    /// Report every claimed epoch in `claimed`, and end the log file names with
    /// `log_suffix`.
    pub(super) fn for_group(mut self, claimed: Arc<AtomicU64>, log_suffix: &str) -> Self {
        self.claimed = claimed;
        self.log_suffix = log_suffix.to_owned();
        self
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Spawn the transmitters (a no-op returning no streams while they run).
    ///
    /// stdout PIPED, not discarded: the per-second `PKT` stats line is the only
    /// per-transmitter proof that bytes offered to this `wfb_tx` actually
    /// reached the radio. See [`ados_radio::tx_liveness`]. The caller MUST
    /// drain both streams — an unread 64 KiB pipe blocks the transmitter in
    /// `fprintf(stdout)`.
    ///
    /// The provisional aux transmitter's stdout is discarded: it carries only
    /// the address deliveries to a drone not yet on this fleet, so its silence
    /// says nothing about the link this box serves and must not end the
    /// generation the way a stalled fleet transmitter does.
    pub fn start(&mut self) -> std::io::Result<TxStdout> {
        if self.running.is_some() {
            return Ok(TxStdout {
                control: None,
                aux: None,
            });
        }
        let epoch = self.epochs.claim();
        self.claimed.store(epoch, Ordering::Relaxed);
        let log = |name: &str| format!("{name}{}.log", self.log_suffix);
        let mut control = spawn_program(
            self.program,
            &with_epoch(&self.control_args, epoch),
            StdoutMode::Piped,
            Some(&log("wfb-gs-tx-control")),
        )?;
        let mut aux = spawn_program(
            self.program,
            &with_epoch(&self.aux_args, epoch),
            StdoutMode::Piped,
            Some(&log("wfb-gs-aux-tx")),
        )?;
        let provisional_aux = match &self.provisional_aux_args {
            Some(args) => Some(spawn_program(
                self.program,
                &with_epoch(args, epoch),
                StdoutMode::Null,
                Some(&log("wfb-gs-provisional-aux-tx")),
            )?),
            None => None,
        };
        let streams = TxStdout {
            control: control.take_stdout(),
            aux: aux.take_stdout(),
        };
        self.running = Some(Running {
            control,
            aux,
            provisional_aux,
        });
        Ok(streams)
    }

    /// Stop the transmitters and return only after every one exited: `SIGTERM`
    /// each group, wait up to 2 s, then `SIGKILL`. Receivers are untouched.
    pub async fn stop(&mut self) {
        if let Some(Running {
            mut control,
            mut aux,
            mut provisional_aux,
        }) = self.running.take()
        {
            tokio::join!(
                control.terminate(TX_STOP_GRACE),
                aux.terminate(TX_STOP_GRACE),
                async {
                    if let Some(p) = provisional_aux.as_mut() {
                        p.terminate(TX_STOP_GRACE).await;
                    }
                }
            );
        }
    }
}

/// `args` with the session epoch (`-e`) ahead of them.
fn with_epoch(args: &[String], epoch: u64) -> Vec<String> {
    let mut full = vec!["-e".to_owned(), epoch.to_string()];
    full.extend_from_slice(args);
    full
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// Every start announces both transmitters under an epoch above the last
    /// one's, so a drone keeps following a ground that restarts its uplink.
    #[tokio::test]
    async fn each_start_passes_a_higher_epoch_to_every_transmitter() {
        let echo = Program {
            bin: "echo",
            lead: &["tx"],
        };
        let args = |port: &str| vec!["-p".to_owned(), port.to_owned(), "wlan0".to_owned()];
        let mut tx = GroundTx::new(echo, args("1"), args("3"), None, KeyEpochs::default());
        let mut last = 0;
        for _ in 0..2 {
            let TxStdout { control, aux } = tx.start().unwrap();
            let mut epochs = Vec::new();
            for (out, port) in [(control, "1"), (aux, "3")] {
                let mut text = String::new();
                out.unwrap().read_to_string(&mut text).await.unwrap();
                let words: Vec<&str> = text.split_whitespace().collect();
                assert_eq!(words[..2], ["tx", "-e"]);
                assert_eq!(words[3..], ["-p", port, "wlan0"]);
                epochs.push(words[2].parse::<u64>().unwrap());
            }
            assert_eq!(epochs[0], epochs[1]);
            assert!(epochs[0] > last);
            last = epochs[0];
            tx.stop().await;
        }
    }
}
