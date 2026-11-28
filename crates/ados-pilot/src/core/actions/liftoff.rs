//! The pilot's side of the supervised lift-off ([`crate::liftoff`]): the FC
//! set up for it before arming, the frames it sends each tick, the
//! operator's stops, and the spin-down and disarm when it stops on the
//! ground.

use ados_protocol::mavlink::ardupilotmega::MavCmd;
use ados_protocol::pilot::{Readiness, Severity, VehicleClass};

use super::STEP_TIMEOUT_MS;
use crate::core::Pilot;
use crate::fc::MASK_POS_VEL_YAW;
use crate::fc_profile::Firmware;
use crate::flows::{Launch, LaunchStep};
use crate::liftoff::prep::{self, PrepCmd, Prepared, FRESH_MS, SPINDOWN_MS, TAKEOFF_TIMEOUT_MS};
use crate::liftoff::{Cmd, Inputs, Liftoff, Stop};

impl Pilot {
    /// This launch lifts off under the pilot.
    pub(in crate::core) fn supervised_liftoff_applies(&self) -> bool {
        self.settings.pilot.supervised_liftoff
            && self.fc.firmware == Some(Firmware::Ardupilot)
            && self.fc.vehicle_class() == VehicleClass::Multirotor
    }

    /// `supervised_liftoff`, while the field-validation switch is off on an
    /// aircraft that would use it: every surface shows the FC's own
    /// take-off runs.
    pub(in crate::core) fn liftoff_switch_item(&self) -> Option<Readiness> {
        let would = self.fc.firmware == Some(Firmware::Ardupilot)
            && self.fc.vehicle_class() == VehicleClass::Multirotor;
        (would && !self.settings.pilot.supervised_liftoff).then(|| Readiness {
            id: "supervised_liftoff".into(),
            ok: false,
            severity: Severity::Warn,
            msg: "Standard take-off. Steady take-off is off.".into(),
            params: Vec::new(),
            fix: None,
        })
    }

    /// Before arming: the FC set up for the lift-off ([`prep::Prep`]).
    /// `Ok(true)` once it reports the setup.
    pub(super) fn liftoff_prepared(&mut self, l: &mut Launch, now_ms: u64) -> Result<bool, String> {
        let Some(s) = l.supervised.as_mut() else {
            return Ok(true);
        };
        let p = &self.fc.params;
        match s.prep.step(now_ms, |n| p.get(n).copied())? {
            Prepared::Ready => Ok(true),
            Prepared::Pending(cmds) => {
                self.liftoff_send(&cmds);
                Ok(false)
            }
        }
    }

    fn liftoff_send(&mut self, cmds: &[PrepCmd]) {
        for c in cmds {
            let m = match *c {
                PrepCmd::ParamSet(name, v) => self.tx().param_set(name, v),
                PrepCmd::ParamRequest(name) => self.tx().param_request(name),
                PrepCmd::MessageInterval(id, hz) => self.tx().command(
                    MavCmd::MAV_CMD_SET_MESSAGE_INTERVAL,
                    [id as f32, 1e6 / hz, 0.0, 0.0, 0.0, 0.0, 0.0],
                ),
            };
            self.mav(m);
        }
    }

    /// The take-off step under supervision: the FC set up (it may have been
    /// armed already), GUIDED confirmed, then the lift-off each tick until it
    /// handed over and the launch height is reached.
    pub(super) fn drive_supervised_takeoff(&mut self, l: &mut Launch, elapsed: u64, now_ms: u64) {
        if l.error.is_some() {
            // A stopped lift-off keeps spinning down until it has disarmed.
            let _ = self.drive_liftoff(l, now_ms);
            return;
        }
        let lifting = l.supervised.as_ref().is_some_and(|s| s.liftoff.is_some());
        if !lifting {
            if !self.in_guided() {
                if elapsed > STEP_TIMEOUT_MS {
                    l.error = Some("mode_refused".into());
                }
                return;
            }
            match self.liftoff_prepared(l, now_ms) {
                Ok(true) => self.liftoff_send(&prep::streams()),
                Ok(false) => return,
                Err(e) => {
                    if self.fc.armed {
                        let m = self.tx().arm(false, false);
                        self.mav(m);
                    }
                    l.error = Some(e);
                    l.step_ms = now_ms;
                    return;
                }
            }
        }
        if let Err(e) = self.drive_liftoff(l, now_ms) {
            // Shown on the surfaces for the error window from now.
            l.error = Some(e);
            l.step_ms = now_ms;
            return;
        }
        let handed_over = l
            .supervised
            .as_ref()
            .and_then(|s| s.liftoff.as_ref())
            .is_some_and(Liftoff::handed_over);
        let stopped = l
            .supervised
            .as_ref()
            .and_then(|s| s.liftoff.as_ref())
            .is_some_and(|lo| lo.stopped().is_some());
        let height = self.agl(now_ms).unwrap_or(0.0);
        if handed_over && height >= 0.9 * l.alt_m {
            l.step = LaunchStep::After;
            l.step_ms = now_ms;
            self.launch_after(l, now_ms);
        } else if !self.fc.armed && !stopped {
            l.error = Some("disarmed".into());
        } else if elapsed > TAKEOFF_TIMEOUT_MS && !stopped {
            l.error = Some("takeoff_timeout".into());
        }
    }

    /// The hover thrust the lift-off ramps against: the airframe's learned
    /// hover, else the FC's `MOT_THST_HOVER`.
    pub(crate) fn liftoff_hover(&self) -> f32 {
        self.airframe
            .trim()
            .filter(|t| t.samples > 0 && t.hover_thr > 0.0)
            .map(|t| t.hover_thr)
            .or_else(|| self.fc.params.get("MOT_THST_HOVER").copied())
            .unwrap_or(0.35)
    }

    /// One tick of the take-off step under supervision. `Err` ends the
    /// launch (the stop is already handled).
    pub(super) fn drive_liftoff(&mut self, l: &mut Launch, now_ms: u64) -> Result<(), String> {
        let hover = self.liftoff_hover();
        let trim = self.airframe.trim();
        let inp = self.liftoff_inputs(now_ms);
        let link_lost = self.link_lost(now_ms);
        let Some(s) = l.supervised.as_mut() else {
            return Ok(());
        };
        let lo = s
            .liftoff
            .get_or_insert_with(|| Liftoff::new(trim, hover, l.alt_m, now_ms));
        if link_lost {
            lo.stop(Stop::Link);
        }
        let cmd = lo.step(&inp);
        if let Some(o) = lo.take_outcome() {
            self.airframe.note_liftoff(&o, now_ms);
            if o.saturated {
                s.detail =
                    self.airframe
                        .imbalance_words(&self.fc, inp.i.unwrap_or_default(), o.thrust);
            }
        }
        if let Some(stop) = lo.stopped() {
            if matches!(stop, Stop::Tipping | Stop::NoTrim) && s.detail.is_none() {
                let thrust = hover;
                s.detail = inp
                    .i
                    .and_then(|i| self.airframe.imbalance_words(&self.fc, i, thrust));
            }
            return self.liftoff_spindown(l, stop, &inp, now_ms);
        }
        match cmd {
            Some(Cmd::Attitude {
                roll,
                pitch,
                yaw,
                thrust,
            }) => {
                let m = self.tx().attitude_target(roll, pitch, yaw, thrust);
                self.mav(m);
            }
            Some(Cmd::Position { pos, vel, yaw }) => {
                let m = self.tx().setpoint(MASK_POS_VEL_YAW, pos, vel, yaw, 0.0);
                self.mav(m);
                self.setpoint = Some(pos);
            }
            None => {}
        }
        Ok(())
    }

    /// Stopped on the ground: thrust at zero at the attitude it has (holding
    /// any other attitude makes the rate loop fight the ground and can flip
    /// it), then a forced disarm once ground contact is confirmed, else the
    /// FC's Land.
    fn liftoff_spindown(
        &mut self,
        l: &mut Launch,
        stop: Stop,
        inp: &Inputs,
        now_ms: u64,
    ) -> Result<(), String> {
        let Some(s) = l.supervised.as_mut() else {
            return Ok(());
        };
        let ground = s.liftoff.as_ref().is_some_and(|lo| lo.ground_contact(inp));
        let since = *s.stopped_ms.get_or_insert(now_ms);
        if s.disarm_sent {
            return if self.fc.armed && self.in_guided() {
                Ok(())
            } else {
                Err(stop.code().into())
            };
        }
        if now_ms.saturating_sub(since) < SPINDOWN_MS {
            if let Some(a) = inp.att {
                let m = self.tx().attitude_target(a.roll, a.pitch, a.yaw, 0.0);
                self.mav(m);
            }
            return Ok(());
        }
        s.disarm_sent = true;
        tracing::warn!(target: "ados_pilot", reason = stop.code(), ground, "pilot_liftoff_stopped");
        if ground {
            let m = self.tx().arm(false, true);
            self.mav(m);
        } else {
            let fam = self.family();
            self.set_mode(fam.land(false), now_ms);
        }
        Ok(())
    }

    fn liftoff_inputs(&self, now_ms: u64) -> Inputs {
        let p = &self.fc.params;
        Inputs {
            now_ms,
            att: self
                .fc
                .attitude
                .filter(|s| now_ms.saturating_sub(s.at_ms) < FRESH_MS)
                .map(|s| s.v),
            local: self.fc.fresh_local(now_ms),
            i: self.fc.rates.fresh_i(now_ms, FRESH_MS),
            motors: prep::motors(&self.fc.rates, |n| p.get(n).copied(), now_ms),
            agl: self.fc.rangefinder_agl(now_ms),
        }
    }

    /// The operator paused or stopped while the lift-off is still on the
    /// ground: it stops and disarms instead of the action's usual hold.
    /// `true` when it took the action.
    pub(super) fn liftoff_operator_stop(&mut self) -> bool {
        let Some(lo) = self
            .launch
            .as_mut()
            .and_then(|l| l.supervised.as_mut())
            .and_then(|s| s.liftoff.as_mut())
        else {
            return false;
        };
        if !lo.on_ground() {
            return false;
        }
        lo.stop(Stop::Operator);
        true
    }

    /// The surfaces' view of the lift-off, with the imbalance added to a
    /// stop's detail.
    pub(in crate::core) fn liftoff_view(l: &Launch) -> Option<ados_protocol::pilot::Liftoff> {
        let s = l.supervised.as_ref()?;
        let mut v = s.liftoff.as_ref()?.view();
        if let (Some(d), "stopped") = (&s.detail, v.phase.as_str()) {
            v.detail = format!("{} {d}", v.detail);
        }
        Some(v)
    }
}
