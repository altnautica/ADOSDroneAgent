//! The running wizard: its step's ticks, records and advances.

use super::*;
use crate::liftoff::Stop;

impl Engine {
    pub(super) fn tick_run(&mut self, now: u64) {
        let Some(adapter) = self.adapter() else {
            return;
        };
        let mut abort: Option<&'static str> = None;
        let mut takeover = false;
        let mut advance = false;
        let mut enter_tuning = false;
        let mut spun_down = false;
        let stranded: Option<bool>;
        {
            let Some(run) = self.run.as_mut() else { return };
            let ground_done = run.single || self.state.ground.state == WizardState::Done;
            let Engine {
                fc,
                params,
                out,
                state,
                inputs,
                snapshot_body,
                tuning,
                pilot_tuning,
                ..
            } = self;
            let mut cx = Cx {
                now,
                wizard: run.wizard,
                fc,
                params,
                out,
                data: &mut state.data,
                adapter,
                inputs,
                ground_done,
                snapshot: snapshot_body.as_deref(),
            };
            let Some(step) = run.steps.get_mut(run.idx) else {
                return;
            };
            if step.flight() && *tuning == Tuning::None && run.wizard == WizardId::Air {
                enter_tuning = true;
            }
            step.tick(&mut cx);
            offer_skip(step.as_mut(), false);
            // Air abort monitor.
            if let Some((reason, over)) = run.stopping {
                // The spin-down a stop asked for is over: the run ends.
                if !step.hop().is_some_and(flight::Hop::lifting_on_ground) {
                    abort = Some(reason);
                    takeover = over;
                    spun_down = true;
                }
            } else if step.flight() && *tuning == Tuning::Held && cx.fc.armed {
                // An operator action ended `tuning`, or the sticks moved.
                let sticks =
                    !step.blends_sticks() && cx.inputs.axes.iter().any(|a| a.abs() > TAKEOVER_AXIS);
                // Below the phase's floor, or on the ground, while it should be cruising.
                let low = step.flight_floor(&cx).and_then(|floor| {
                    let h = flight::height(&cx);
                    if (cx.fc.on_ground() && cx.fc.landed.is_some())
                        || h.is_some_and(|h| h < flight::GROUND_CONTACT_M)
                    {
                        Some("ground_contact")
                    } else {
                        h.is_some_and(|h| h < floor).then_some("altitude_floor")
                    }
                });
                if !*pilot_tuning || sticks || cx.inputs.lift_stop == Some(Stop::Operator) {
                    abort = Some("operator");
                    takeover = true;
                } else if cx.inputs.link_lost || cx.inputs.lift_stop.is_some() {
                    abort = Some("link_loss");
                } else if let Some(r) = low {
                    abort = Some(r);
                } else if cx.fc.battery(now).is_some_and(|p| p < ABORT_BATTERY_PCT) {
                    abort = Some("battery");
                } else if cx.fc.wind.is_some_and(|(_, s, _)| s > ABORT_WIND_MPS) {
                    abort = Some("wind");
                } else if let (Some((l, _)), Some(c)) = (cx.fc.local, cx.data.box_center) {
                    use ados_protocol::mavlink::ardupilotmega::MavVtolState as V;
                    run.fw_flown |= matches!(
                        cx.fc.vtol_state,
                        Some(
                            V::MAV_VTOL_STATE_FW
                                | V::MAV_VTOL_STATE_TRANSITION_TO_FW
                                | V::MAV_VTOL_STATE_TRANSITION_TO_MC
                        )
                    );
                    let d = ((l[0] - c[0]).powi(2) + (l[1] - c[1]).powi(2)).sqrt();
                    if d > adapter.tuning_box_m(run.fw_flown) {
                        abort = Some("drift");
                    }
                }
            }
            let failed_up = step.hop_mut().is_some_and(flight::Hop::take_stranded);
            stranded = (failed_up && cx.fc.armed && !cx.fc.on_ground())
                .then(|| flight::fixedwing_flight(&cx));
            if abort.is_none() && run.stopping.is_none() {
                let st = step.core().state;
                if st == StepState::Done || st == StepState::Skipped {
                    advance = true;
                }
            }
        }
        if enter_tuning {
            self.tuning = Tuning::Requested;
            self.out.effect(Effect::EnterTuning);
        }
        if let Some(reason) = abort {
            if spun_down {
                self.abort_air(reason, takeover, now);
            } else {
                self.stop_air(reason, takeover, now);
            }
            return;
        }
        if let Some(plane) = stranded {
            // A take-off failed in the air: the step says why, and nothing
            // else commands the aircraft until it is down.
            self.abort_flight = Some(AbortFlight {
                hop: flight::Hop::default(),
                plane,
            });
        }
        self.record_current(now);
        if advance {
            self.advance(now);
        }
        // Effects some steps raise directly are already in the outbox.
    }

    /// Persists the current step's state, blockers and result: an ended
    /// wizard still shows why a step failed (an air abort's trigger).
    pub(super) fn record_current(&mut self, now: u64) {
        let Some(run) = self.run.as_ref() else { return };
        let Some(step) = run.steps.get(run.idx) else {
            return;
        };
        let core = step.core();
        let rec = json!({"state": core.state, "blockers": core.blockers, "result": core.result, "at": self.iso(now)});
        let wr = match run.wizard {
            WizardId::Ground => &mut self.state.ground,
            WizardId::Air => &mut self.state.air,
        };
        if wr.steps.get(step.id()) != Some(&rec) {
            let changed_state =
                wr.steps.get(step.id()).and_then(|r| r.get("state")) != rec.get("state");
            wr.steps.insert(step.id().to_string(), rec);
            if changed_state {
                self.persist(now);
                self.wizard_dirty = true;
            }
        }
    }

    /// Files the aircraft state, the put-back journal with it. False when it
    /// did not reach the disk.
    pub(super) fn persist(&mut self, now: u64) -> bool {
        let Some(uid) = self.uid.clone() else {
            return false;
        };
        self.state.put_back = self.params.journal();
        self.state.updated_at = Some(self.iso(now));
        if let Some(a) = self.adapter() {
            self.state.firmware = Some(a.fw.as_str().into());
            self.state.vehicle_class = Some(a.class.as_str().into());
        }
        self.state.firmware_version = self.fc.version_string();
        if let Err(e) = self.store.save(&uid, &self.state) {
            tracing::warn!(error = %e, "fc_setup_save_failed");
            return false;
        }
        self.params.journal_saved();
        true
    }

    /// Files a changed put-back journal. Runs before any queued write goes
    /// out: a temporary write whose journal did not reach the disk fails
    /// instead of being sent.
    pub(super) fn file_journal(&mut self, now: u64) {
        let awaited = self.params.journal_awaited();
        if !self.params.journal_dirty() || !awaited && now < self.journal_retry_ms {
            return;
        }
        if !self.persist(now) {
            self.journal_retry_ms = now + JOURNAL_RETRY_MS;
            self.params.refuse_unsaved();
        }
    }

    pub(super) fn ensure_snapshot(&mut self, now: u64) {
        if self.state.data.snapshot.is_some() && self.snapshot_body.is_some() {
            return;
        }
        let Some(uid) = self.uid.clone() else { return };
        if !self.params.complete() {
            return;
        }
        let body = self
            .params
            .to_param_file(&format!("ADOS FC setup snapshot {}", self.iso(now)));
        match self.store.write_snapshot(&uid, &self.iso(now), &body) {
            Ok(name) => {
                self.state.data.snapshot = Some(name);
                self.snapshot_body = Some(body);
                self.persist(now);
            }
            Err(e) => tracing::warn!(error = %e, "fc_setup_snapshot_failed"),
        }
    }

    /// Begin the step at `run.idx`, skipping inapplicable ones.
    pub(super) fn begin_current(&mut self, now: u64) {
        let Some(adapter) = self.adapter() else {
            return;
        };
        loop {
            let needs_snapshot = self
                .run
                .as_ref()
                .and_then(|r| r.steps.get(r.idx))
                .is_some_and(|s| s.id() != "detect" && s.id() != "preflight");
            if needs_snapshot {
                self.ensure_snapshot(now);
            }
            let Some(run) = self.run.as_mut() else { return };
            let single = run.single;
            let ground_done = single || self.state.ground.state == WizardState::Done;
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
                wizard: run.wizard,
                fc,
                params,
                out,
                data: &mut state.data,
                adapter,
                inputs,
                ground_done,
                snapshot: snapshot_body.as_deref(),
            };
            let Some(step) = run.steps.get_mut(run.idx) else {
                return;
            };
            if let Some(reason) = step.skip_reason(&cx) {
                step.on_skipped(reason, &mut cx);
                step.core_mut().skip(reason);
                step.core_mut().blockers = vec![format!("setup.blocker.{reason}")];
                if single {
                    self.record_current(now);
                    self.finish_run(now);
                    return;
                }
                self.record_current(now);
                let Some(run) = self.run.as_mut() else {
                    return;
                };
                run.idx += 1;
                if run.idx >= run.steps.len() {
                    self.finish_run(now);
                    return;
                }
                continue;
            }
            step.begin(&mut cx);
            offer_skip(step.as_mut(), true);
            takeoff_gate::blocker_args(step.as_mut(), adapter.class);
            self.wizard_dirty = true;
            self.record_current(now);
            return;
        }
    }

    pub(super) fn advance(&mut self, now: u64) {
        let Some(run) = self.run.as_mut() else { return };
        let next = run
            .resume_at
            .take()
            .filter(|at| *at > run.idx)
            .unwrap_or(run.idx + 1);
        if next >= run.steps.len() {
            self.finish_run(now);
            return;
        }
        run.idx = next;
        self.begin_current(now);
    }

    pub(super) fn finish_run(&mut self, now: u64) {
        let Some(run) = self.run.take() else { return };
        if !run.single {
            let failed = run
                .steps
                .iter()
                .any(|s| s.core().state == StepState::Failed);
            let wr = match run.wizard {
                WizardId::Ground => &mut self.state.ground,
                WizardId::Air => &mut self.state.air,
            };
            wr.state = if failed {
                WizardState::Failed
            } else {
                WizardState::Done
            };
            if !failed {
                wr.completed_at = Some(iso_utc(self.epoch_offset_ms + now));
            }
        }
        if run.wizard == WizardId::Air {
            // A plane ends airborne: return home, then hand back.
            if let Some(a) = self.adapter() {
                if self.fc.armed && !self.fc.on_ground() {
                    let plane = a.class == Class::Fixedwing
                        || (a.class == Class::Vtol
                            && self.fc.vtol_state == Some(ados_protocol::mavlink::ardupilotmega::MavVtolState::MAV_VTOL_STATE_FW));
                    self.abort_flight = Some(AbortFlight {
                        hop: flight::Hop::default(),
                        plane,
                    });
                } else {
                    self.release_tuning();
                }
            }
        }
        self.wizard_dirty = true;
        self.persist(now);
    }

    pub(super) fn fail_current(&mut self, blocker: &str, now: u64) {
        if let Some(run) = self.run.as_mut() {
            if let Some(s) = run.steps.get_mut(run.idx) {
                s.core_mut().fail(blocker);
                offer_skip(s.as_mut(), false);
            }
        }
        self.record_current(now);
        self.wizard_dirty = true;
    }
}
