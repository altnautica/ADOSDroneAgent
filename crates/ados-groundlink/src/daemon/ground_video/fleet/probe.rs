//! Asks one drone which streams it publishes.
//!
//! Each drone is asked by its own task, so one that does not answer costs the
//! others nothing.

use std::net::SocketAddr;
use std::time::Duration;

use ados_fleet_link::{Peer, Station};
use http::Method;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};

use super::Timing;

/// The drone's own account of its encoders. `dual` in the answer is true when
/// it runs two and so publishes `grid` beside `main`.
const TIER_ROUTE: &str = "/api/video/tier";

/// Deadline for one question: long enough for a lost connection attempt to be
/// sent again.
const ASK_TIMEOUT: Duration = Duration::from_secs(4);
/// The largest answer read.
const MAX_ANSWER: usize = 64 * 1024;

/// What a drone said, and when.
#[derive(Debug, Clone, Copy)]
pub struct Answer {
    pub dual: bool,
    pub at: Instant,
}

/// The task asking one drone. Dropping it stops the asking.
pub struct Probe {
    answers: watch::Receiver<Option<Answer>>,
    task: JoinHandle<()>,
}

impl Probe {
    /// Ask the drone of `slot` at `at`, whose pairing key is `api_key`, from now
    /// on.
    pub fn start(slot: u8, at: SocketAddr, api_key: &str, timing: Timing) -> Self {
        let (tx, answers) = watch::channel(None);
        let drone = Peer::new(at, api_key);
        let task = tokio::spawn(async move {
            let station = Station::default();
            // One warning per run of refusals.
            let mut refused = false;
            loop {
                let wait = match ask(&station, &drone).await {
                    Some(Ok(dual)) => {
                        refused = false;
                        let at = Instant::now();
                        tx.send_replace(Some(Answer { dual, at }));
                        timing.recheck
                    }
                    Some(Err(status)) => {
                        if !refused {
                            tracing::warn!(slot, status, "fleet_video_drone_gives_no_streams");
                            refused = true;
                        }
                        timing.ask_again
                    }
                    None => timing.ask_again,
                };
                tokio::time::sleep(wait).await;
            }
        });
        Self { answers, task }
    }

    /// The last thing the drone said; `None` while it has not answered yet.
    pub fn latest(&self) -> Option<Answer> {
        *self.answers.borrow()
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Ask once whether the drone runs two encoders. `None` when the drone itself
/// did not answer, the status when the answer does not say.
async fn ask(station: &Station, drone: &Peer) -> Option<Result<bool, u16>> {
    let question = station.call(drone, Method::GET, TIER_ROUTE, None, MAX_ANSWER);
    let answer = timeout(ASK_TIMEOUT, question).await.ok()?.ok()?;
    let dual = answer
        .status
        .is_success()
        .then(|| serde_json::from_slice::<Value>(&answer.body).ok()?["dual"].as_bool())
        .flatten();
    Some(dual.ok_or(answer.status.as_u16()))
}
