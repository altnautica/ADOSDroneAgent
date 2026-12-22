//! The `setup.*` operations: start, run a step, act on it, abort, revert.

use super::*;

impl Engine {
    pub(super) fn wizard_blockers(&self, w: WizardId, now: u64) -> Vec<String> {
        let mut b = Vec::new();
        if !self.fc.link_alive(now) {
            b.push("setup.blocker.no_fc".into());
            return b;
        }
        match self.adapter() {
            None => b.push("setup.blocker.detecting".into()),
            Some(a) if a.fw == Fw::Other => b.push("setup.blocker.unsupported_firmware".into()),
            _ => {}
        }
        if w == WizardId::Air && self.state.ground.state != WizardState::Done {
            b.push("setup.blocker.ground_not_done".into());
        }
        if w == WizardId::Ground && self.fc.armed {
            b.push("setup.blocker.armed".into());
        }
        if self.running() {
            b.push("setup.blocker.wizard_running".into());
        }
        b
    }

    pub(super) fn new_run(&self, w: WizardId) -> Option<Run> {
        let a = self.adapter()?;
        let steps = a.steps(w).iter().filter_map(|id| steps::make(id)).collect();
        Some(Run {
            wizard: w,
            steps,
            idx: 0,
            single: false,
            fw_flown: false,
        })
    }

    pub fn start(&mut self, w: WizardId, now: u64) -> Value {
        let b = self.wizard_blockers(w, now);
        if let Some(first) = b.first() {
            return reply_err(first.trim_start_matches("setup.blocker."));
        }
        let Some(run) = self.new_run(w) else {
            return reply_err("detecting");
        };
        self.run = Some(run);
        self.last_abort = None;
        if w == WizardId::Air {
            self.forget_tuning_box();
        }
        let wr = match w {
            WizardId::Ground => &mut self.state.ground,
            WizardId::Air => &mut self.state.air,
        };
        wr.state = WizardState::Running;
        wr.steps.clear();
        self.begin_current(now);
        self.persist(now);
        json!({"ok": true, "wizard": self.wizard_view(w, now)})
    }

    /// An air run that starts on the ground takes its tuning box from where
    /// it takes off this time, never a box kept from an earlier session
    /// (another field, or a GPS fix taken before it settled).
    pub(super) fn forget_tuning_box(&mut self) {
        if !self.fc.armed {
            self.state.data.box_center = None;
            self.state.data.box_latlon = None;
        }
    }

    pub fn run_step(&mut self, w: WizardId, step: &str, now: u64) -> Value {
        let mut b = self.wizard_blockers(w, now);
        b.retain(|x| {
            x != "setup.blocker.ground_not_done" || w == WizardId::Air && step != "preflight"
        });
        if let Some(first) = b.first() {
            return reply_err(first.trim_start_matches("setup.blocker."));
        }
        let Some(a) = self.adapter() else {
            return reply_err("detecting");
        };
        if !a.steps(w).contains(&step) {
            return reply_err("unknown_step");
        }
        if w == WizardId::Air && step != "preflight" {
            // A lone air step still needs the preflight conditions.
            let pf = {
                let Engine {
                    fc,
                    params,
                    out,
                    state,
                    inputs,
                    ..
                } = self;
                let cx = Cx {
                    now,
                    wizard: w,
                    fc,
                    params,
                    out,
                    data: &mut state.data,
                    adapter: a,
                    inputs,
                    ground_done: true,
                    snapshot: None,
                };
                steps::preflight::blockers(&cx)
            };
            if let Some(first) = pf.first() {
                return reply_err(first.trim_start_matches("setup.blocker."));
            }
        }
        let Some(s) = steps::make(step) else {
            return reply_err("unknown_step");
        };
        if w == WizardId::Air {
            self.forget_tuning_box();
        }
        self.last_abort = None;
        self.run = Some(Run {
            wizard: w,
            steps: vec![s],
            idx: 0,
            single: true,
            fw_flown: false,
        });
        self.begin_current(now);
        let view = self.current_view();
        json!({"ok": true, "step": view})
    }

    pub fn action(
        &mut self,
        w: WizardId,
        step: &str,
        action: &str,
        args: &Map<String, Value>,
        now: u64,
    ) -> Value {
        let Some(adapter) = self.adapter() else {
            return reply_err("detecting");
        };
        if action == "abort" {
            return self.abort(w, now);
        }
        if action == "revert" {
            let name = args
                .get("snapshot")
                .and_then(Value::as_str)
                .map(str::to_string);
            return self.revert(name.as_deref(), now);
        }
        // Every other action but skip and retry drives the FC: with no FC
        // heard from (one that did not come back from a reboot, say) it
        // would "complete" against the cached parameters or time out later.
        if !matches!(action, "skip" | "retry") && !self.fc.link_alive(now) {
            return reply_err("no_fc");
        }
        let ground_done = self.state.ground.state == WizardState::Done;
        let tuning = self.tuning;
        let res = {
            let Some(run) = self.run.as_mut() else {
                return reply_err("not_running");
            };
            if run.wizard != w {
                return reply_err("not_running");
            }
            let Some(s) = run.steps.get_mut(run.idx) else {
                return reply_err("not_running");
            };
            if s.id() != step {
                return reply_err("not_current_step");
            }
            if action == "skip" {
                if !s.optional() || matches!(s.core().state, StepState::Running) && s.flight() {
                    return reply_err("not_skippable");
                }
                s.core_mut().skip("operator");
                Ok(())
            } else if action == "retry" && s.core().state != StepState::Failed {
                Err("not_failed")
            } else if s.flight()
                && tuning != Tuning::Held
                && (action == "start" || action == "resume_yaw")
            {
                Err("tuning_pending")
            } else {
                let Engine {
                    fc,
                    params,
                    out,
                    state,
                    inputs,
                    snapshot_body,
                    ..
                } = self;
                let mut cx = Cx {
                    now,
                    wizard: w,
                    fc,
                    params,
                    out,
                    data: &mut state.data,
                    adapter,
                    inputs,
                    ground_done,
                    snapshot: snapshot_body.as_deref(),
                };
                let r = if action == "retry" {
                    s.retry(&mut cx);
                    Ok(())
                } else {
                    s.action(action, args, &mut cx)
                };
                offer_skip(s.as_mut(), action == "retry");
                r
            }
        };
        match res {
            Err(e) => reply_err(e),
            Ok(()) => {
                self.wizard_dirty = true;
                self.record_current(now);
                let view = self.current_view();
                let done = view
                    .as_ref()
                    .is_some_and(|v| matches!(v.state, StepState::Done | StepState::Skipped));
                if done {
                    self.advance(now);
                }
                json!({"ok": true, "step": view})
            }
        }
    }

    pub fn abort(&mut self, w: WizardId, now: u64) -> Value {
        let matches = self.run.as_ref().is_some_and(|r| r.wizard == w);
        if !matches {
            return reply_err("not_running");
        }
        if w == WizardId::Air && self.fc.armed {
            self.abort_air("operator_abort", false, now);
        } else {
            let Some(adapter) = self.adapter() else {
                return reply_err("detecting");
            };
            if let Some(mut run) = self.run.take() {
                let Engine {
                    fc,
                    params,
                    out,
                    state,
                    inputs,
                    ..
                } = self;
                let mut cx = Cx {
                    now,
                    wizard: w,
                    fc,
                    params,
                    out,
                    data: &mut state.data,
                    adapter,
                    inputs,
                    ground_done: true,
                    snapshot: None,
                };
                if let Some(s) = run.steps.get_mut(run.idx) {
                    if !s.core().state.is_terminal() {
                        s.abort(&mut cx);
                        s.core_mut().fail("setup.blocker.cancelled");
                    }
                }
                self.run = Some(run);
                self.record_current(now);
                if self.run.take().is_some_and(|run| !run.single) {
                    let wr = match w {
                        WizardId::Ground => &mut self.state.ground,
                        WizardId::Air => &mut self.state.air,
                    };
                    wr.state = WizardState::Aborted;
                }
            }
            self.release_tuning();
            self.persist(now);
        }
        self.wizard_dirty = true;
        json!({"ok": true, "wizard": self.wizard_view(w, now)})
    }

    /// Restore a snapshot (default: the setup snapshot), disarmed only.
    pub fn revert(&mut self, name: Option<&str>, now: u64) -> Value {
        if self.fc.armed {
            return reply_err("armed");
        }
        if self
            .run
            .as_ref()
            .is_some_and(|r| !r.single || r.wizard == WizardId::Air)
            && self.fc.armed
        {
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
        let n = self.params.restore(&body, |_| true);
        let _ = now;
        json!({"ok": true, "restored": n, "snapshot": name})
    }

    pub fn request(&mut self, op: &str, body: &Value, now: u64) -> Value {
        let wiz = || {
            body.get("wizard")
                .and_then(Value::as_str)
                .and_then(WizardId::parse)
        };
        let empty = Map::new();
        match op {
            "setup.list" => serde_json::to_value(self.view(now)).unwrap_or(Value::Null),
            "setup.start" => match wiz() {
                Some(w) => self.start(w, now),
                None => reply_err("bad_wizard"),
            },
            "setup.resume" => match wiz() {
                Some(w) => self.resume(w, now),
                None => reply_err("bad_wizard"),
            },
            "setup.run_step" => match (wiz(), body.get("step").and_then(Value::as_str)) {
                (Some(w), Some(s)) => self.run_step(w, s, now),
                _ => reply_err("bad_args"),
            },
            "setup.action" => {
                let (Some(w), Some(s), Some(a)) = (
                    wiz(),
                    body.get("step").and_then(Value::as_str),
                    body.get("action").and_then(Value::as_str),
                ) else {
                    return reply_err("bad_args");
                };
                let args = body
                    .get("args")
                    .and_then(Value::as_object)
                    .unwrap_or(&empty)
                    .clone();
                self.action(w, s, a, &args, now)
            }
            "setup.abort" => match wiz() {
                Some(w) => self.abort(w, now),
                None => reply_err("bad_wizard"),
            },
            "setup.revert" => {
                let name = body.get("snapshot").and_then(Value::as_str);
                self.revert(name, now)
            }
            _ => reply_err("unknown_op"),
        }
    }
}
