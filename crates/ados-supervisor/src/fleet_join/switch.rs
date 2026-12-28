//! Moving a drone from another saved Wi-Fi to the fleet's network.
//!
//! NetworkManager stays on a network that works, so a drone on its operator's
//! Wi-Fi would never look for the one in its join file. An address in the ground
//! station's range proves nothing: two routers often use the same one. So while
//! the ground station does not answer, the drone looks which saved network its
//! Wi-Fi is on.
//!
//! A look runs as a task of its own, because a scan and a move take most of a
//! minute and the join goes on reporting meanwhile.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::fleet_join::{secret_digest, JoinFile};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::JoinHost;

/// How long NetworkManager has to bring the drone onto the network by itself.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long after one try to move the next one is due.
const PACE: Duration = Duration::from_secs(60);

/// Each try the network turned down doubles the wait, up to this: it costs the
/// drone the Wi-Fi it is on for a moment.
const SLOWEST_PACE: Duration = Duration::from_secs(600);

/// What came of a try to move.
#[derive(Clone, PartialEq, Eq)]
enum Outcome {
    /// The aircraft may not lose its link now.
    Waits,
    OutOfRange,
    Failed(String),
    Moved,
}

/// What one look found.
struct Look {
    /// Whether the drone's Wi-Fi is on the fleet's network.
    on_network: bool,
    /// The try to move, when one was due.
    tried: Option<Outcome>,
}

/// A look under way.
struct Task {
    /// The join file it is for, by the digest of its token.
    token: String,
    /// Whether it may move the drone.
    may_move: bool,
    started: Instant,
    look: JoinHandle<Look>,
}

pub(super) struct Switch {
    /// The join file the drone works on, by the digest of its token.
    token: String,
    /// When the next try to move is due.
    due: Instant,
    /// How many tries in a row the network turned down.
    failures: u32,
    /// What the last look found; `None` before the first.
    on_network: Option<bool>,
    /// What came of the last try.
    tried: Option<Outcome>,
    task: Option<Task>,
}

impl Switch {
    pub(super) fn new() -> Self {
        Self {
            token: String::new(),
            due: Instant::now() + PATIENCE,
            failures: 0,
            on_network: None,
            tried: None,
            task: None,
        }
    }

    /// Start afresh for the join file `token`, whose network was saved just now.
    /// A look for another file runs to its end, and nothing comes of it.
    pub(super) fn restart(&mut self, token: String) {
        let task = self.task.take();
        *self = Self {
            token,
            task,
            ..Self::new()
        };
    }

    /// The ground station answered.
    pub(super) fn reached(&mut self) {
        self.due = Instant::now() + PATIENCE;
        self.failures = 0;
        self.tried = None;
    }

    /// Whether the drone may be moving now, and its links come and go.
    pub(super) fn is_moving(&self) -> bool {
        self.task.as_ref().is_some_and(|task| task.may_move)
    }

    /// Whether the last look found the drone's Wi-Fi on no or another network.
    pub(super) fn is_elsewhere(&self) -> bool {
        self.on_network == Some(false)
    }

    /// Take in what a finished look found.
    pub(super) async fn collect(&mut self, ssid: &str) {
        let Some(task) = self.task.take_if(|task| task.look.is_finished()) else {
            return;
        };
        let Ok(look) = task.look.await else {
            return;
        };
        if task.token != self.token {
            return;
        }
        self.on_network = Some(look.on_network);
        if look.on_network {
            self.due = Instant::now() + PATIENCE;
            self.failures = 0;
        }
        match &look.tried {
            // One that waits runs as soon as it may.
            None | Some(Outcome::Waits | Outcome::Moved) => {}
            Some(Outcome::OutOfRange) => self.due = task.started + PACE,
            Some(Outcome::Failed(_)) => {
                self.failures = self.failures.saturating_add(1);
                let pace = PACE * 2u32.saturating_pow(self.failures.min(8));
                self.due = task.started + pace.min(SLOWEST_PACE);
            }
        }
        if look.tried.is_some() && look.tried != self.tried {
            match &look.tried {
                None => {}
                Some(Outcome::Waits) => tracing::info!(ssid, "fleet_wifi_switch_waits_armed"),
                Some(Outcome::OutOfRange) => tracing::info!(ssid, "fleet_wifi_switch_out_of_range"),
                Some(Outcome::Failed(why)) => {
                    tracing::warn!(ssid, error = %why, "fleet_wifi_switch_failed")
                }
                Some(Outcome::Moved) => tracing::info!(ssid, "fleet_wifi_switched"),
            }
        }
        if look.tried.is_some() || look.on_network {
            self.tried = look.tried;
        }
    }

    /// The ground station does not answer: look where the drone is, and move it
    /// when that is due. One look at a time. `pending` is the join file.
    pub(super) fn look<H: JoinHost + 'static>(
        &mut self,
        host: &Arc<H>,
        pending: &Path,
        ssid: &str,
    ) {
        if self.task.is_some() {
            return;
        }
        let started = Instant::now();
        let may_move = started >= self.due;
        let (host, pending) = (Arc::clone(host), pending.to_path_buf());
        let (token, ssid) = (self.token.clone(), ssid.to_string());
        self.task = Some(Task {
            token: token.clone(),
            may_move,
            started,
            look: tokio::spawn(async move {
                if host.on_fleet_network().await {
                    return Look {
                        on_network: true,
                        tried: None,
                    };
                }
                let tried = if may_move {
                    attempt(&*host, &ssid, pending, &token).await
                } else {
                    None
                };
                Look {
                    on_network: tried == Some(Outcome::Moved),
                    tried,
                }
            }),
        });
    }

    /// What the operator is told while the drone has not reached the ground
    /// station of `file` over its network.
    pub(super) fn waiting(&self, file: &JoinFile) -> String {
        if self.on_network == Some(true) {
            return format!(
                "On the network {}, but the ground station's address {} is not on it. Copy a new join file to the drone.",
                file.ssid, file.gs_addr
            );
        }
        let more = match &self.tried {
            None | Some(Outcome::Moved) => "",
            Some(Outcome::Waits) => " The drone moves to it once it is disarmed.",
            Some(Outcome::OutOfRange) => " It is not in range.",
            Some(Outcome::Failed(_)) => " The network did not take this drone. Check its Wi-Fi password in the ground station's settings and copy a new join file.",
        };
        format!("Waiting for the network {}.{more}", file.ssid)
    }
}

/// Move the drone to the network `ssid`. `None` when its join file is gone or
/// another one by the time that could happen.
async fn attempt<H: JoinHost>(
    host: &H,
    ssid: &str,
    pending: PathBuf,
    token: &str,
) -> Option<Outcome> {
    // A scan takes the radio off its channel too.
    if !host.link_may_drop().await {
        return Some(Outcome::Waits);
    }
    if !host.network_in_range(ssid).await {
        return Some(Outcome::OutOfRange);
    }
    // The scan took seconds, long enough to arm or to drop the join.
    if !host.link_may_drop().await {
        return Some(Outcome::Waits);
    }
    if !JoinFile::read(&pending).is_ok_and(|file| secret_digest(&file.token) == token) {
        return None;
    }
    Some(match host.activate_network().await {
        Ok(()) => Outcome::Moved,
        Err(why) => Outcome::Failed(why),
    })
}
