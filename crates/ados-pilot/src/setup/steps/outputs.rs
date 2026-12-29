//! `outputs`: motor order and spin direction, control-surface directions.
//!
//! Motors spin one at a time (DO_MOTOR_TEST at 5 % for 2 s; PX4
//! ACTUATOR_TEST) behind a "Propellers are removed" hold-confirm, and the
//! operator answers whether the right motor spun and whether it spun the
//! right way. A wrong direction on a DShot ESC is fixed in software and
//! checked again after the reboot ([`dshot`]); otherwise the step asks for two
//! motor wires to be swapped.
//!
//! Surfaces: ArduPilot refuses MAV_CMD_DO_SET_SERVO on any output assigned
//! to a flight-control function (`AP_ServoRelayEvents::do_set_servo`), so
//! surfaces are driven the way the pilot's sticks would: MANUAL mode,
//! disarmed, a 30 % MANUAL_CONTROL demand on the tested axis. A wrong answer
//! flips `SERVOn_REVERSED`. Trims are then learned in flight
//! (`SERVO_AUTO_TRIM` = 1).

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavResult};
use serde_json::{json, Map, Value};

use crate::setup::adapters::ardupilot_copter::{self, MotorDef};
use crate::setup::adapters::{ardupilot_plane, Mode};
use crate::setup::fcstate::{Class, Fw};
use crate::setup::schema::{obj, Action, ActionStyle, Confirm};
use crate::setup::step::{step_core, writes_settled, ActErr, Cx, Reboot, Rebooted, Step, StepCore};

mod dshot;
mod items;
use items::*;

/// Motor test throttle (%) and duration (s).
pub const MOTOR_PCT: f32 = 5.0;
pub const MOTOR_S: f32 = 2.0;
/// Surface deflection demand.
pub const SURFACE_DEMAND: f32 = 0.3;
/// How long a surface is held deflected (ms).
const SURFACE_HOLD_MS: u64 = 3000;
/// MANUAL_CONTROL refresh while a surface is held.
const MANUAL_PERIOD_MS: u64 = 100;

#[derive(Debug, Clone, PartialEq)]
enum Item {
    /// `dir`: the frame prescribes a spin direction to check.
    Motor {
        def: MotorDef,
        px4: bool,
        dir: bool,
    },
    Surface {
        channel: u8,
        function: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ask {
    /// Waiting for the operator to run the test.
    Ready,
    /// The output is moving.
    Moving {
        since: u64,
        until: u64,
    },
    Position,
    Direction,
    /// Which ESC type to reverse the motor on.
    Esc,
    Surface,
}

pub struct Outputs {
    core: StepCore,
    items: Vec<Item>,
    idx: usize,
    ask: Ask,
    last_manual: u64,
    /// Motors spun in the wrong place. This list, `swap` and `reversed_dshot`
    /// name a motor by its number on the motor-order picture.
    wrong_position: Vec<u8>,
    /// Motors to fix by swapping wires.
    swap: Vec<u8>,
    reversed_dshot: Vec<u8>,
    reversed_servo: Vec<u8>,
    /// The operator's answer on the ESC type, once asked.
    esc: Option<dshot::Esc>,
    /// Motors reversed in software, to spin again after the reboot.
    recheck: Vec<Item>,
    rechecking: bool,
    /// Outputs the first pass tests.
    tested: usize,
    finishing: bool,
    reboot: Reboot,
    final_result: Map<String, Value>,
}

impl Default for Outputs {
    fn default() -> Self {
        Outputs {
            core: StepCore::default(),
            items: Vec::new(),
            idx: 0,
            ask: Ask::Ready,
            last_manual: 0,
            wrong_position: Vec::new(),
            swap: Vec::new(),
            reversed_dshot: Vec::new(),
            reversed_servo: Vec::new(),
            esc: None,
            recheck: Vec::new(),
            rechecking: false,
            tested: 0,
            finishing: false,
            reboot: Reboot::default(),
            final_result: Map::new(),
        }
    }
}

impl Outputs {
    fn show_current(&mut self, cx: &Cx) {
        let total = self.items.len();
        self.core.progress = Some(self.idx as f32 / total.max(1) as f32);
        match self.items.get(self.idx).cloned() {
            Some(Item::Motor { def, dir, .. }) => {
                self.core.set_live("output_kind", "motor");
                self.core.set_live("output_index", def.seq);
                self.core.set_live("motor_number", def.num);
                if dir {
                    self.core
                        .set_live("expected_dir", if def.cw { "cw" } else { "ccw" });
                } else {
                    self.core.live.remove("expected_dir");
                }
                // The motor questions read "motor {n}": the number on the motor-order image.
                self.core.args.insert("n".into(), json!(def.num));
            }
            Some(Item::Surface { channel, function }) => {
                self.core.set_live("output_kind", "surface");
                self.core.set_live("output_index", channel);
                self.core.live.remove("motor_number");
                self.core.live.remove("expected_dir");
                self.core.args.insert("n".into(), json!(channel));
                if let Some((q, _)) = ardupilot_plane::surface_test(function) {
                    self.core.set_live("question_key", q);
                }
                if let Some(w) = &cx.data.wing {
                    self.core.image = Some(format!("surfaces_{w}"));
                }
            }
            None => {}
        }
    }

    fn test_action(&self) -> Action {
        match self.items.get(self.idx) {
            Some(Item::Motor { .. }) => {
                Action::new("test", ActionStyle::Primary, Confirm::HoldPropsOff)
            }
            _ => Action::primary("test"),
        }
    }

    fn ready(&mut self, cx: &Cx) {
        self.ask = Ask::Ready;
        self.core.live.remove("question_key");
        self.show_current(cx);
        self.core
            .wait_user(vec![self.test_action(), Action::secondary("cancel")]);
    }

    fn yes_no(&mut self, ask: Ask, question: &str) {
        self.ask = ask;
        self.core.set_live("question_key", question);
        self.core.wait_user(vec![
            Action::primary("answer_yes"),
            Action::secondary("answer_no"),
        ]);
    }

    fn next(&mut self, cx: &mut Cx) {
        self.idx += 1;
        if self.idx < self.items.len() {
            self.ready(cx);
        } else {
            self.finish(cx);
        }
    }

    fn finish(&mut self, cx: &mut Cx) {
        if cx.adapter.fw == Fw::ArduPilot
            && self.items.iter().any(|i| matches!(i, Item::Surface { .. }))
        {
            cx.params.set("SERVO_AUTO_TRIM", 1.0);
        }
        self.final_result = obj([
            ("tested", json!(self.tested)),
            ("reversed_dshot", json!(self.reversed_dshot)),
            ("reversed_servo", json!(self.reversed_servo)),
            ("swap_wires", json!(self.swap)),
            ("wrong_position", json!(self.wrong_position)),
        ]);
        self.finishing = true;
        self.core.live.remove("question_key");
        self.core.running();
    }

    fn spin(&mut self, cx: &mut Cx) {
        match self.items.get(self.idx).cloned() {
            Some(Item::Motor { def, px4, .. }) => {
                let params = if px4 {
                    // The motor by its number: 1 is motor 1.
                    let motor = def.num as f32;
                    [MOTOR_PCT / 100.0, MOTOR_S, 0.0, 0.0, motor, 0.0, 0.0]
                } else {
                    // Instance in test-sequence order, throttle in percent.
                    [def.seq as f32, 0.0, MOTOR_PCT, MOTOR_S, 0.0, 0.0, 0.0]
                };
                cx.out.cmd(motor_test(px4), params);
                self.ask = Ask::Moving {
                    since: cx.now,
                    until: cx.now + (MOTOR_S * 1000.0) as u64,
                };
            }
            Some(Item::Surface { .. }) => {
                self.ask = Ask::Moving {
                    since: cx.now,
                    until: cx.now + SURFACE_HOLD_MS,
                };
                self.last_manual = 0;
            }
            None => {}
        }
        self.core.running();
    }

    fn surface_demand(function: u8) -> (f32, f32, f32) {
        // (pitch x, roll y, yaw r) for MANUAL_CONTROL: x > 0 is nose down.
        match function {
            ardupilot_plane::FN_AILERON => (0.0, SURFACE_DEMAND, 0.0),
            ardupilot_plane::FN_RUDDER => (0.0, 0.0, SURFACE_DEMAND),
            _ => (-SURFACE_DEMAND, 0.0, 0.0),
        }
    }
}

/// Why the running motor test counts for nothing: the FC refused it, or
/// (`over`) never answered. A motor nobody turned must not be asked about.
fn motor_refusal(cx: &Cx, px4: bool, since: u64, over: bool) -> Option<&'static str> {
    match cx.fc.ack_since(motor_test(px4) as u32, since) {
        Some(MavResult::MAV_RESULT_ACCEPTED | MavResult::MAV_RESULT_IN_PROGRESS) => None,
        Some(_) => Some("setup.blocker.motor_test_refused"),
        None => over.then_some("setup.blocker.motor_test_no_answer"),
    }
}

fn motor_test(px4: bool) -> MavCmd {
    if px4 {
        MavCmd::MAV_CMD_ACTUATOR_TEST
    } else {
        MavCmd::MAV_CMD_DO_MOTOR_TEST
    }
}

impl Step for Outputs {
    step_core!("outputs");

    fn begin(&mut self, cx: &mut Cx) {
        *self = Outputs::default();
        let mut items = Vec::new();
        if cx.adapter.class != Class::Multirotor && cx.adapter.fw == Fw::ArduPilot {
            items.extend(surfaces(cx));
            self.core.body_variant = Some(if cx.adapter.class == Class::Vtol {
                "vtol"
            } else {
                "plane"
            });
        }
        if cx.adapter.class != Class::Fixedwing || cx.adapter.fw == Fw::Px4 {
            match motors(cx) {
                Ok((img, m)) => {
                    self.core.image = img.map(str::to_string);
                    items.extend(m);
                }
                Err(e) => {
                    self.core.fail(&format!("setup.blocker.{e}"));
                    return;
                }
            }
        }
        self.tested = items.len();
        self.items = items;
        if self.items.is_empty() {
            self.core.skip("no_outputs");
            return;
        }
        self.ready(cx);
    }

    fn tick(&mut self, cx: &mut Cx) {
        if self.reboot.active() {
            match self.reboot.tick(cx) {
                Rebooted::Waiting => {}
                Rebooted::Back => self.begin_recheck(cx),
                Rebooted::Lost => {
                    self.core.phase_key = None;
                    self.core.fail("setup.blocker.timeout");
                }
            }
            return;
        }
        if self.finishing {
            match writes_settled(cx) {
                None => {}
                Some(Err(_)) => {
                    self.finishing = false;
                    self.core.fail("setup.blocker.param_write_failed");
                }
                Some(Ok(())) => {
                    self.finishing = false;
                    if !self.recheck.is_empty() {
                        self.core.phase_key = Some("rebooting".into());
                        self.reboot.start(cx);
                    } else {
                        self.complete();
                    }
                }
            }
            return;
        }
        if let Ask::Moving { since, until } = self.ask {
            let item = self.items.get(self.idx).cloned();
            if let Some(Item::Surface { function, .. }) = item {
                if cx.now.saturating_sub(self.last_manual) >= MANUAL_PERIOD_MS {
                    self.last_manual = cx.now;
                    let (x, y, r) = Self::surface_demand(function);
                    cx.out.manual(x, y, 0.0, r);
                }
            }
            if let Some(Item::Motor { px4, .. }) = item {
                if let Some(blocker) = motor_refusal(cx, px4, since, cx.now >= until) {
                    self.ask = Ask::Ready;
                    self.core.fail(blocker);
                    return;
                }
            }
            if cx.now >= until {
                match item {
                    Some(Item::Motor { .. }) => {
                        self.yes_no(Ask::Position, "setup.question.motor_position")
                    }
                    Some(Item::Surface { function, .. }) => {
                        let q = ardupilot_plane::surface_test(function)
                            .map(|(q, _)| q)
                            .unwrap_or("");
                        self.yes_no(Ask::Surface, q);
                    }
                    None => {}
                }
            } else if matches!(item, Some(Item::Surface { .. })) {
                // Ask while the surface is still deflected.
                let q = item
                    .as_ref()
                    .and_then(|i| {
                        if let Item::Surface { function, .. } = i {
                            ardupilot_plane::surface_test(*function)
                        } else {
                            None
                        }
                    })
                    .map(|(q, _)| q)
                    .unwrap_or("");
                self.core.set_live("question_key", q);
            }
        }
    }

    fn action(&mut self, id: &str, _args: &Map<String, Value>, cx: &mut Cx) -> Result<(), ActErr> {
        if cx.fc.armed {
            return Err("armed");
        }
        match (id, self.ask) {
            ("test", Ask::Ready) => {
                if matches!(self.items.get(self.idx), Some(Item::Surface { .. }))
                    && !cx.adapter.in_mode(cx.fc.custom_mode, Mode::Manual)
                {
                    if let Some((m, s)) = cx.adapter.mode(Mode::Manual) {
                        cx.out.set_mode(m, s);
                    }
                }
                self.spin(cx);
                Ok(())
            }
            ("answer_yes", Ask::Position) => {
                if matches!(
                    self.items.get(self.idx),
                    Some(Item::Motor { dir: false, .. })
                ) {
                    self.next(cx);
                } else {
                    self.yes_no(Ask::Direction, "setup.question.motor_direction");
                }
                Ok(())
            }
            ("answer_no", Ask::Position) => {
                if let Some(Item::Motor { def, .. }) = self.items.get(self.idx) {
                    self.wrong_position.push(def.num);
                }
                self.next(cx);
                Ok(())
            }
            ("answer_yes", Ask::Direction) | ("answer_yes", Ask::Surface) => {
                self.next(cx);
                Ok(())
            }
            ("answer_no", Ask::Direction) => self.wrong_direction(cx),
            ("esc_blheli32", Ask::Esc) => self.esc_answered(cx, Some(dshot::ESC_BLHELI32)),
            ("esc_blheli_s", Ask::Esc) => self.esc_answered(cx, Some(dshot::ESC_BLHELI_S)),
            ("esc_other", Ask::Esc) => self.esc_answered(cx, None),
            ("answer_no", Ask::Surface) => {
                let Some(Item::Surface { channel, .. }) = self.items.get(self.idx).cloned() else {
                    return Err("bad_state");
                };
                let name = format!("SERVO{channel}_REVERSED");
                let cur = cx.params.get(&name).unwrap_or(0.0);
                cx.params.set(&name, if cur == 0.0 { 1.0 } else { 0.0 });
                self.reversed_servo.push(channel);
                self.next(cx);
                Ok(())
            }
            ("cancel", _) => {
                self.abort(cx);
                Ok(())
            }
            _ => Err("bad_state"),
        }
    }

    fn abort(&mut self, _cx: &mut Cx) {
        self.ask = Ask::Ready;
        self.core.fail("setup.blocker.cancelled");
    }
}

impl Outputs {
    fn complete(&mut self) {
        self.core.phase_key = None;
        let result = std::mem::take(&mut self.final_result);
        if !self.wrong_position.is_empty() {
            self.core.result = Some(result);
            self.core.fail("setup.blocker.motor_position");
        } else if !self.swap.is_empty() {
            self.core.result = Some(result);
            self.core.fail("setup.blocker.swap_motor_wires");
        } else {
            self.core.done(result);
        }
    }
}
