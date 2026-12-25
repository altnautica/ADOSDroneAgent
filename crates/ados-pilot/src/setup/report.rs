//! What surfaces read: the wizard and step views, the setup report, the
//! stream frames and the `setup_needed` item.

use super::*;

impl Engine {
    /// The running step, as surfaces see it.
    pub fn current_view(&self) -> Option<StepView> {
        let run = self.run.as_ref()?;
        let s = run.steps.get(run.idx)?;
        Some(s.core().view(run.wizard, s.id()))
    }

    /// The running step's id, `None` without a run.
    pub fn active_step(&self) -> Option<&'static str> {
        let run = self.run.as_ref()?;
        run.steps.get(run.idx).map(|s| s.id())
    }

    /// The `setup.blocker.aborted_<reason>` key of the air wizard's last
    /// abort that the operator did not ask for, for [`ABORT_SHOW_MS`] after
    /// it and until the next run: the pilot state carries it so every
    /// surface says why the wizard stopped.
    pub fn last_abort(&self, now: u64) -> Option<String> {
        self.last_abort
            .as_ref()
            .filter(|(_, t)| now.saturating_sub(*t) < ABORT_SHOW_MS)
            .map(|(k, _)| k.clone())
    }

    pub(super) fn wizard_view(&self, w: WizardId, now: u64) -> WizardView {
        let wr = match w {
            WizardId::Ground => &self.state.ground,
            WizardId::Air => &self.state.air,
        };
        let ids: Vec<&str> = self
            .adapter()
            .map(|a| a.steps(w).to_vec())
            .unwrap_or_default();
        let live = self.run.as_ref().filter(|r| r.wizard == w);
        let steps = ids
            .iter()
            .map(|id| {
                if let Some(s) = live.and_then(|r| r.steps.iter().find(|s| s.id() == *id)) {
                    if s.core().state != StepState::Pending
                        || live.is_some_and(|r| r.steps.get(r.idx).is_some_and(|c| c.id() == *id))
                    {
                        return s.core().view(w, id);
                    }
                }
                let mut v = step::StepCore::default().view(w, id);
                if let Some(rec) = wr.steps.get(*id) {
                    if let Some(st) = rec
                        .get("state")
                        .and_then(|s| serde_json::from_value(s.clone()).ok())
                    {
                        v.state = st;
                    }
                    v.result = rec.get("result").and_then(Value::as_object).cloned();
                    if let Some(b) = rec
                        .get("blockers")
                        .and_then(|b| serde_json::from_value(b.clone()).ok())
                    {
                        v.blockers = b;
                    }
                }
                v
            })
            .collect();
        let blockers = if wr.state == WizardState::Running {
            Vec::new()
        } else {
            self.wizard_blockers(w, now)
        };
        WizardView {
            id: w,
            state: wr.state,
            available: blockers.is_empty(),
            blockers,
            completed_at: wr.completed_at.clone(),
            steps,
        }
    }

    pub fn view(&self, now: u64) -> SetupView {
        let a = self.adapter();
        let mut report_steps = Map::new();
        for wr in [&self.state.ground, &self.state.air] {
            for (k, v) in &wr.steps {
                if let Some(r) = v.get("result").filter(|r| !r.is_null()) {
                    report_steps.insert(k.clone(), r.clone());
                }
            }
        }
        SetupView {
            v: 1,
            uid: self.uid.clone(),
            uid_source: self.uid_source,
            firmware: a.map(|a| a.fw.as_str().to_string()),
            firmware_version: self.fc.version_string(),
            vehicle_class: a.map(|a| a.class.as_str().to_string()),
            running: self.run.as_ref().and_then(|r| {
                r.steps.get(r.idx).map(|s| Running {
                    wizard: r.wizard,
                    step: s.id().to_string(),
                })
            }),
            wizards: vec![
                self.wizard_view(WizardId::Ground, now),
                self.wizard_view(WizardId::Air, now),
            ],
            report: Report {
                date: self
                    .state
                    .ground
                    .completed_at
                    .clone()
                    .or(self.state.updated_at.clone()),
                firmware: a.map(|a| a.fw.as_str().to_string()),
                firmware_version: self.fc.version_string(),
                vehicle_class: a.map(|a| a.class.as_str().to_string()),
                steps: report_steps,
                snapshots: self
                    .uid
                    .as_deref()
                    .map(|u| self.store.snapshots(u))
                    .unwrap_or_default(),
            },
            revert: self.revert_view(),
        }
    }

    /// Stream frames due now: the running step at 5 Hz, and the wizard when
    /// its state changed.
    pub fn frames(&mut self, now: u64) -> Vec<StreamFrame> {
        let mut out = Vec::new();
        if self.wizard_dirty {
            self.wizard_dirty = false;
            let w = self.run.as_ref().map(|r| r.wizard);
            for id in [WizardId::Ground, WizardId::Air] {
                if w.is_none() || w == Some(id) {
                    out.push(StreamFrame::Wizard {
                        ts_ms: self.epoch_offset_ms + now,
                        data: self.wizard_view(id, now),
                    });
                }
            }
        }
        if now.saturating_sub(self.last_stream_ms) >= STREAM_PERIOD_MS {
            if let Some(v) = self.current_view() {
                self.last_stream_ms = now;
                out.push(StreamFrame::Step {
                    ts_ms: self.epoch_offset_ms + now,
                    data: v,
                });
            }
        }
        out
    }

    /// The `setup_needed` readiness item, `None` when setup is complete.
    pub fn setup_needed(&self, now: u64) -> Option<SetupNeed> {
        if self.reverting() {
            return Some(SetupNeed {
                msg: "Setup is restoring the saved parameters".to_string(),
                step: "detect".to_string(),
            });
        }
        let names = self.params.owed();
        if !names.is_empty() {
            return Some(SetupNeed {
                msg: format!(
                    "Setup has temporary flight controller values to put back: {}",
                    names.join(", ")
                ),
                step: "detect".to_string(),
            });
        }
        if let Some(t) = self
            .fc
            .texts
            .iter()
            .rev()
            .filter(|(_, t, _)| now.saturating_sub(*t) <= PREARM_WINDOW_MS)
            .map(|(_, _, s)| s)
            .find(|s| statustext::needs_calibration(s))
        {
            let l = t.to_ascii_lowercase();
            let want = if l.contains("compass") {
                "compass"
            } else if l.contains("gyro") {
                "gyro"
            } else {
                "accel"
            };
            let step = self
                .adapter()
                .filter(|a| a.steps(WizardId::Ground).contains(&want))
                .map_or_else(|| self.first_unfinished_ground_step(), |_| want);
            return Some(SetupNeed {
                // The FC message group shows the PreArm line itself; this item
                // carries the plain text, so the two read (and dedupe) alike.
                msg: statustext::without_arm_prefix(t).to_string(),
                step: step.to_string(),
            });
        }
        self.uid.as_ref()?;
        (self.state.ground.state != WizardState::Done).then(|| SetupNeed {
            msg: "Aircraft setup not completed".to_string(),
            step: self.first_unfinished_ground_step().to_string(),
        })
    }

    /// The first ground step after detection the records do not show done
    /// or skipped; `frame` when none is known.
    pub(super) fn first_unfinished_ground_step(&self) -> &'static str {
        self.adapter()
            .and_then(|a| {
                a.steps(WizardId::Ground)
                    .iter()
                    .copied()
                    .filter(|id| *id != "detect")
                    .find(|id| !resume::step_finished(&self.state.ground.steps, id))
            })
            .unwrap_or("frame")
    }
}
