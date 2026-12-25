//! Restoring a saved parameter snapshot, start to finish: the writes, the
//! reboot the boot-time ones need, and a check that every value came back.
//! From its first write the aircraft is one nobody has set up: both wizards
//! read not started, so the pilot does not arm it on yesterday's "done".

use serde_json::{json, Value};

use super::schema::{Revert, RevertState};
use super::step::{writes_settled, Reboot, Rebooted};
use super::store::WizardRecord;
use super::*;

/// Written, rebooted and checked at most this often: a parameter hidden until
/// the reboot is only there to be written the second time.
const PASSES: u32 = 2;

pub(super) struct Job {
    snapshot: String,
    body: String,
    reboot: Reboot,
    passes: u32,
    state: RevertState,
    /// Parameters that did not take their saved value.
    failed: Vec<String>,
}

impl Job {
    fn running(&self) -> bool {
        matches!(self.state, RevertState::Writing | RevertState::Restarting)
    }

    fn fail(&mut self, names: Vec<String>) {
        self.state = RevertState::Failed;
        self.failed = names;
    }

    fn step(&mut self, cx: &mut Cx) {
        match self.state {
            RevertState::Writing => match writes_settled(cx) {
                None => {}
                Some(Err(names)) => self.fail(names),
                // Armed meanwhile, the FC would not reboot.
                Some(Ok(())) if cx.fc.armed => self.fail(Vec::new()),
                Some(Ok(())) => {
                    self.reboot.start(cx);
                    self.state = RevertState::Restarting;
                }
            },
            RevertState::Restarting => match self.reboot.tick(cx) {
                Rebooted::Waiting => {}
                Rebooted::Lost => self.fail(Vec::new()),
                Rebooted::Back => {
                    let wrong = cx.params.differing(&self.body);
                    if wrong.is_empty() {
                        self.state = RevertState::Done;
                    } else if self.passes < PASSES {
                        self.passes += 1;
                        cx.params.restore(&self.body);
                        self.state = RevertState::Writing;
                    } else {
                        self.fail(wrong);
                    }
                }
            },
            RevertState::Done | RevertState::Failed => {}
        }
    }
}

impl Engine {
    /// A snapshot is being restored.
    pub(super) fn reverting(&self) -> bool {
        self.revert.as_ref().is_some_and(Job::running)
    }

    /// The restore as surfaces show it, until the next one or the next run.
    pub(super) fn revert_view(&self) -> Option<Revert> {
        self.revert.as_ref().map(|j| Revert {
            snapshot: j.snapshot.clone(),
            state: j.state,
            failed: j.failed.clone(),
        })
    }

    /// Restore a snapshot (default: the setup snapshot), disarmed only and
    /// with no wizard running. The reply says it began;
    /// [`SetupView::revert`] how it goes.
    pub fn revert(&mut self, name: Option<&str>, now: u64) -> Value {
        if self.fc.armed {
            return reply_err("armed");
        }
        if !self.fc.link_alive(now) {
            return reply_err("no_fc");
        }
        if self.running() || self.reverting() {
            return reply_err("wizard_running");
        }
        let Some(uid) = self.uid.clone() else {
            return reply_err("detecting");
        };
        let name = name
            .map(str::to_string)
            .or_else(|| self.state.data.snapshot.clone());
        let Some(name) = name else {
            return reply_err("no_snapshot");
        };
        let Some(body) = self.store.read_snapshot(&uid, &name) else {
            return reply_err("no_snapshot");
        };
        self.params.take_failed();
        let writes = self.params.restore(&body);
        tracing::info!(snapshot = %name, writes, "fc_setup_revert");
        self.revert = Some(Job {
            snapshot: name.clone(),
            body,
            reboot: Reboot::default(),
            passes: 1,
            state: RevertState::Writing,
            failed: Vec::new(),
        });
        self.last_abort = None;
        self.not_set_up(now);
        json!({"ok": true, "writes": writes, "snapshot": name})
    }

    pub(super) fn tick_revert(&mut self, now: u64) {
        let Some(adapter) = self.adapter() else {
            return;
        };
        let Engine {
            revert,
            fc,
            params,
            out,
            state,
            inputs,
            ..
        } = self;
        let Some(job) = revert.as_mut().filter(|j| j.running()) else {
            return;
        };
        let was = job.state;
        job.step(&mut Cx {
            now,
            wizard: WizardId::Ground,
            fc,
            params,
            out,
            data: &mut state.data,
            adapter,
            inputs,
            ground_done: false,
            snapshot: None,
        });
        if job.state == was {
            return;
        }
        let ended = !job.running();
        tracing::info!(state = ?job.state, failed = ?job.failed, "fc_setup_revert_state");
        self.wizard_dirty = true;
        if ended {
            self.not_set_up(now);
        }
    }

    /// Neither wizard has run on the parameters the FC now holds.
    fn not_set_up(&mut self, now: u64) {
        self.state.ground = WizardRecord::default();
        self.state.air = WizardRecord::default();
        self.state.data.autotune_yaw_pending = false;
        self.wizard_dirty = true;
        self.persist(now);
    }
}
