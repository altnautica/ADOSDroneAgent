//! Mode, gain and stick helpers the autotune phases share.

use super::*;
use crate::setup::takeoff_gate::MIN_TAKEOFF_PCT;

impl Autotune {
    pub(super) fn tune_mode(&self, cx: &Cx) -> Mode {
        match (cx.adapter.fw, cx.adapter.class, self.stage) {
            (Fw::Px4, _, _) => Mode::Posctl,
            (_, Class::Vtol, Stage::Copter) => Mode::Qautotune,
            _ => Mode::Autotune,
        }
    }

    /// The position-hold mode an ArduPilot copter-style tune is entered from.
    /// ArduCopter refuses AUTOTUNE from GUIDED ("init failed": only modes
    /// with `allows_autotune`, i.e. STABILIZE, ALT_HOLD, LOITER, POSHOLD),
    /// and from LOITER it keeps position between twitches; QAUTOTUNE holds
    /// position when entered from QLOITER.
    pub(super) fn hold_mode(&self, cx: &Cx) -> Option<Mode> {
        match (cx.adapter.fw, cx.adapter.class) {
            (Fw::ArduPilot, Class::Multirotor) => Some(Mode::Loiter),
            (Fw::ArduPilot, Class::Vtol) => Some(Mode::Qloiter),
            _ => None,
        }
    }

    /// The FC would not take the tune mode: land and say so.
    pub(super) fn refused(&mut self, cx: &mut Cx) {
        self.hop.land(cx);
        self.phase = Phase::Idle;
        self.core.fail("setup.blocker.tuning_refused");
    }

    pub(super) fn axes_param(&self, cx: &Cx) -> String {
        format!("{}_AXES", cx.adapter.autotune_prefix())
    }

    pub(super) fn manual(&mut self, cx: &mut Cx, x: f32, y: f32, z: f32, r: f32) {
        if cx.now.saturating_sub(self.last_manual) >= MANUAL_MS {
            self.last_manual = cx.now;
            cx.out.manual(x, y, z, r);
        }
    }

    pub(super) fn snapshot_gains(&mut self, cx: &Cx) {
        self.before = cx
            .adapter
            .report_gains()
            .into_iter()
            .filter_map(|n| cx.params.get(&n).map(|v| (n, json!(v))))
            .collect();
    }

    pub(super) fn start_copter_round(&mut self, cx: &mut Cx) {
        self.stage = Stage::Copter;
        self.snapshot_round(cx);
        self.hop.start(cx, TUNE_ALT_M);
        self.phase = Phase::TakeOff;
        self.core.phase_key = Some(if self.yaw_round { "yaw" } else { "roll_pitch" }.into());
    }

    pub(super) fn start_plane(&mut self, cx: &mut Cx) {
        self.stage = Stage::Plane;
        self.snapshot_round(cx);
        self.to.start(cx);
        self.phase = Phase::PlanePosition;
        self.core.phase_key = Some("plane".into());
    }

    /// The gains as the round starts: an abort puts back only those of the
    /// round's own axes that it has not finished.
    fn snapshot_round(&mut self, cx: &Cx) {
        self.round_before = cx
            .adapter
            .report_gains()
            .into_iter()
            .filter_map(|n| cx.params.get(&n).map(|v| (n, json!(v))))
            .collect();
    }

    /// `name` is a gain the round under way tunes on an axis it has not
    /// finished. A finished round (landed and saved, waiting for the battery
    /// swap, or reading its gains back) owns none.
    pub(super) fn in_open_round(&self, cx: &Cx, name: &str) -> bool {
        let open = matches!(
            self.phase,
            Phase::TakeOff
                | Phase::Settle { .. }
                | Phase::Params
                | Phase::Tuning { .. }
                | Phase::LandSave
                | Phase::PlanePosition
                | Phase::PlaneTuning { .. }
        );
        if !open {
            return false;
        }
        let plane_gain = name.starts_with("RLL_RATE_") || name.starts_with("PTCH_RATE_");
        let axis = gain_axis(name);
        match self.stage {
            Stage::Plane => plane_gain && axis.is_none_or(|a| !self.plane_done.contains(&a)),
            Stage::Copter if cx.adapter.fw == Fw::Px4 => true,
            Stage::Copter => {
                let round_axis = match axis {
                    Some(Axis::Yaw) => self.yaw_round,
                    Some(_) => !self.yaw_round,
                    None => true,
                };
                !plane_gain && round_axis && axis.is_none_or(|a| !self.copter_done.contains(&a))
            }
        }
    }
}

/// The axis a gain parameter belongs to, from its name.
fn gain_axis(name: &str) -> Option<Axis> {
    if name.contains("RLL") || name.contains("ROLL") {
        Some(Axis::Roll)
    } else if name.contains("PIT") || name.contains("PTCH") {
        Some(Axis::Pitch)
    } else if name.contains("YAW") {
        Some(Axis::Yaw)
    } else {
        None
    }
}

/// What the wait before the yaw round asks for: a fresh battery, or only the
/// operator's start.
pub(super) fn yaw_key(cx: &Cx) -> &'static str {
    if cx.fc.battery(cx.now).is_some_and(|p| p >= MIN_TAKEOFF_PCT) {
        "yaw_ready"
    } else {
        "battery_swap"
    }
}

impl Autotune {
    /// The copter-style round landed: on to the next one, or to the end when
    /// the FC did not report every axis of it saved.
    pub(super) fn after_copter(&mut self, cx: &mut Cx) {
        let round: &[Axis] = if self.yaw_round {
            &[Axis::Yaw]
        } else {
            &[Axis::Roll, Axis::Pitch]
        };
        if !round.iter().all(|a| self.copter_done.contains(a)) {
            self.incomplete = true;
            self.read_gains(cx);
            return;
        }
        if !self.yaw_round && cx.adapter.fw == Fw::ArduPilot {
            cx.data.autotune_yaw_pending = true;
            self.phase = Phase::YawWait;
            self.core.phase_key = Some(yaw_key(cx).into());
            self.core.wait_user(vec![
                Action::take_off("resume_yaw"),
                Action::secondary("skip_yaw"),
            ]);
            return;
        }
        cx.data.autotune_yaw_pending = false;
        self.after_yaw(cx);
    }

    /// The hover axes are finished: a VTOL's wing is next, once the operator
    /// starts it.
    pub(super) fn after_yaw(&mut self, cx: &mut Cx) {
        if cx.adapter.class == Class::Vtol && cx.adapter.fw == Fw::ArduPilot {
            self.phase = Phase::WingWait;
            self.core.phase_key = Some("wing_ready".into());
            self.core.wait_user(vec![
                Action::take_off("start_wing"),
                Action::danger("abort"),
            ]);
        } else {
            self.read_gains(cx);
        }
    }

    pub(super) fn read_gains(&mut self, cx: &mut Cx) {
        cx.params.take_unreadable();
        for n in cx.adapter.report_gains() {
            if cx.params.has(&n) {
                cx.params.read(&n);
            }
        }
        self.phase = Phase::ReadGains;
    }

    /// The axes the FC says it saved.
    pub(super) fn note_saved(&mut self, cx: &mut Cx) {
        for e in self.tick_texts(cx) {
            if let TuneEvent::Saved(ax) = e {
                self.copter_done.extend(ax);
            }
        }
    }

    pub(super) fn tick_texts(&mut self, cx: &mut Cx) -> Vec<TuneEvent> {
        let (texts, cursor) = cx.fc.texts_after(self.text_cursor);
        self.text_cursor = cursor;
        let mut ev = Vec::new();
        for t in texts {
            if let Some(e) = parse_tune(&t) {
                self.core.set_live("last_text", t.clone());
                ev.push(e);
            }
        }
        ev
    }
}
