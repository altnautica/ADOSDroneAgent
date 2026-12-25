//! The FC's own failsafes against the wizard, and the landing or return an
//! air abort flies.

use super::*;
use crate::liftoff::Stop;

impl Engine {
    pub fn tick(&mut self, now: u64) {
        // Load identity and parameters as soon as an FC appears.
        if self.fc.heartbeat_ms.is_some() {
            if self.fc.version_ms.is_none() && now.saturating_sub(self.version_asked_ms) >= 2000 {
                self.version_asked_ms = now;
                self.out.request_message(MSG_AUTOPILOT_VERSION);
            }
            if !self.loading && !self.params.complete() && !self.fc.armed {
                self.loading = true;
                self.params.request_all(&mut self.out.msgs, now);
            }
        }
        self.adopt_identity(now);
        // Before any queued write goes out: an FC failsafe stops the wizard first.
        self.check_fc_failsafe(now);
        // A temporary value lives no longer than the run that wrote it.
        if self.run.is_none() {
            self.params.put_back_all();
        }
        self.keep_return_height(now);
        self.file_journal(now);
        self.params.tick(&mut self.out.msgs, now);
        self.tick_revert(now);
        self.tick_abort_flight(now);
        self.tick_run(now);
    }

    /// The FC has taken over: it flies a failsafe mode the wizard did not
    /// command (its battery, link or RC failsafe, or the pilot's mode
    /// switch). The wizard stops at once and hands the aircraft back. It
    /// sends no mode command, and of the parameter writes it had queued only
    /// the put-backs of values it changed (a step's temporary limits, the
    /// gains of a discarded tune) go out. The FC's low or critical battery
    /// warning alone is no failsafe: the FC may have no action set for it. It
    /// is the `battery_warning` abort, which puts back the same values and
    /// flies the wizard's own landing; if the FC then acts, its mode change
    /// is the failsafe and the wizard's landing yields to it.
    pub(super) fn check_fc_failsafe(&mut self, now: u64) {
        for m in self.out.modes_sent.drain(..) {
            self.own_modes.push((m, now));
        }
        let last = self.own_modes.len().saturating_sub(1);
        let mut i = 0;
        self.own_modes.retain(|(_, t)| {
            let keep = i == last || now.saturating_sub(*t) < OWN_MODE_MS;
            i += 1;
            keep
        });
        let (texts, cursor) = self.fc.texts_after(self.fs_text_cursor);
        self.fs_text_cursor = cursor;
        // A failsafe is a mode the FC enters: a lone step started in flight in
        // FBWA or CIRCLE flies on from it.
        let mode = self.fc.custom_mode;
        let entered = self.fs_mode_seen.replace(mode) != Some(mode);
        let flying = self.fc.armed
            && (self.abort_flight.is_some()
                || self.run.as_ref().is_some_and(|r| {
                    r.wizard == WizardId::Air && r.steps.get(r.idx).is_some_and(|s| s.flight())
                }));
        let Some(adapter) = self.adapter() else {
            return;
        };
        if !flying || adapter.fw != Fw::ArduPilot {
            return;
        }
        let fs_mode = entered
            && fc_failsafe_mode(adapter.class, mode)
            && !self.own_modes.iter().any(|(m, _)| *m == mode);
        let battery_text = texts.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.contains("battery") && (l.contains(" low") || l.contains("critical"))
        });
        let reason = if fs_mode {
            "fc_failsafe"
        } else if battery_text && self.run.is_some() {
            "battery_warning"
        } else {
            return;
        };
        if self.run.is_some() {
            if fs_mode {
                self.abort_air(reason, false, now);
            } else {
                self.stop_air(reason, false, now);
            }
        } else if reason == "fc_failsafe" {
            // The wizard's own abort landing or return yields to the FC's.
            tracing::warn!(reason, "fc_setup_abort_flight_yields");
            self.abort_flight = None;
            self.release_tuning();
        }
        self.params.drop_forward_writes();
    }

    pub(super) fn tick_abort_flight(&mut self, now: u64) {
        let Some(adapter) = self.adapter() else {
            return;
        };
        let Some(af) = self.abort_flight.as_mut() else {
            return;
        };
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
            wizard: WizardId::Air,
            fc,
            params,
            out,
            data: &mut state.data,
            adapter,
            inputs,
            ground_done: true,
            snapshot: None,
        };
        if af.plane {
            flight::set_mode(&mut cx, Mode::Rtl);
            self.abort_flight = None;
            self.release_tuning();
            return;
        }
        if af.hop.leg == flight::Leg::Idle {
            af.hop.land(&mut cx);
        }
        af.hop.tick(&mut cx);
        if matches!(af.hop.leg, flight::Leg::Landed | flight::Leg::Failed(_)) {
            self.abort_flight = None;
            self.release_tuning();
        }
    }

    pub(super) fn release_tuning(&mut self) {
        if self.tuning != Tuning::None {
            self.tuning = Tuning::None;
            self.out.effect(Effect::ExitTuning { operator: false });
        }
    }

    /// End the air run for `reason` ([`Engine::abort_air`]). A take-off still
    /// on the ground stops first: motors to idle, then the disarm. The run
    /// ends once it has.
    pub(super) fn stop_air(&mut self, reason: &'static str, takeover: bool, now: u64) {
        let why = if reason == "link_loss" {
            Stop::Link
        } else {
            Stop::Operator
        };
        if let Some(run) = self.run.as_mut() {
            let hop = run.steps.get_mut(run.idx).and_then(|s| s.hop_mut());
            if hop.is_some_and(|h| h.stop_lift(why)) {
                run.stopping.get_or_insert((reason, takeover));
                return;
            }
        }
        self.abort_air(reason, takeover, now);
    }

    pub(super) fn abort_air(&mut self, reason: &'static str, takeover: bool, now: u64) {
        let Some(adapter) = self.adapter() else {
            return;
        };
        tracing::warn!(reason, takeover, "fc_setup_air_abort");
        // A landing already under way for the run is this abort's to decide on.
        self.abort_flight = None;
        if !matches!(reason, "operator" | "operator_abort") {
            self.last_abort = Some((format!("setup.blocker.aborted_{reason}"), now));
        }
        let ground_done = self.state.ground.state == WizardState::Done;
        if let Some(run) = self.run.as_mut() {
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
            if let Some(s) = run.steps.get_mut(run.idx) {
                s.abort(&mut cx);
                s.core_mut()
                    .fail(&format!("setup.blocker.aborted_{reason}"));
            }
        }
        self.record_current(now);
        if let Some(run) = self.run.take() {
            if !run.single {
                let wr = match run.wizard {
                    WizardId::Ground => &mut self.state.ground,
                    WizardId::Air => &mut self.state.air,
                };
                wr.state = WizardState::Aborted;
            }
        }
        if takeover {
            // The operator has the sticks: the pilot holds. On the ground
            // there is nothing to hold: the motors stop.
            if self.fc.armed && self.fc.on_ground() {
                self.out.arm(false);
            }
            self.tuning = Tuning::None;
            if self.pilot_tuning {
                self.out.effect(Effect::ExitTuning { operator: true });
            }
        } else if reason == "fc_failsafe" {
            // The FC flies its failsafe: no mode command goes over it, and the pilot
            // yields to the FC.
            self.release_tuning();
        } else if self.fc.armed && !self.fc.on_ground() {
            let plane = adapter.class == Class::Fixedwing
                || self.fc.vtol_state
                    == Some(ados_protocol::mavlink::ardupilotmega::MavVtolState::MAV_VTOL_STATE_FW);
            self.abort_flight = Some(AbortFlight {
                hop: flight::Hop::default(),
                plane,
            });
        } else {
            // On the ground with the motors armed there is nothing to land:
            // they stop.
            if self.fc.armed {
                self.out.arm(false);
            }
            self.release_tuning();
        }
        self.wizard_dirty = true;
        self.persist(now);
    }
}
