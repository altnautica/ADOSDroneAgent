//! The air wizard's take-off on an ArduPilot multirotor: the supervised
//! lift-off ([`crate::liftoff`]) instead of the FC's own NAV_TAKEOFF, with
//! the FC set up the way the pilot's launch sets it up
//! ([`crate::liftoff::prep::Prep`]).
//!
//! The lift-off ramps against the pilot's hover estimate: the airframe's
//! learned hover, else `MOT_THST_HOVER`. On the `first_hover` step of a new
//! airframe that is the FC's untuned default, which the step itself measures.
//! A stop on the ground fails the hop with the stop's code; what the
//! lift-off found goes to the pilot's airframe health as an effect.

use crate::fc::{Attitude, LocalPos};
use crate::liftoff::prep::{
    self, Prep, PrepCmd, Prepared, DISARM_RESEND_MS, FRESH_MS, SPINDOWN_MS,
};
use crate::liftoff::{Cmd, Inputs, Liftoff, Stop};
use crate::setup::adapters::Mode;
use crate::setup::fcstate::{Class, Fw};
use crate::setup::out::Effect;
use crate::setup::step::Cx;

use super::in_mode;

/// This vehicle's take-off is the supervised lift-off.
pub fn applies(cx: &Cx) -> bool {
    cx.inputs.supervised_liftoff
        && cx.adapter.fw == Fw::ArduPilot
        && cx.adapter.class == Class::Multirotor
}

/// One tick's result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lift {
    Lifting,
    /// Off the ground, the position target climbing to the hop's height.
    HandedOver,
    /// Stopped on the ground and spun down: the hop fails with this code.
    Stopped(&'static str),
    /// The position was lost off the ground: the FC is landing it, and the
    /// hop fails with this code.
    LostPosition(&'static str),
}

/// A supervised take-off in progress.
#[derive(Debug, Clone, Default)]
pub struct Supervised {
    prep: Prep,
    lo: Option<Liftoff>,
    stopped_ms: Option<u64>,
    disarm_ms: Option<u64>,
}

impl Supervised {
    /// Before arming: `Ok(true)` once the FC reports the setup.
    pub fn prepared(&mut self, cx: &mut Cx) -> Result<bool, &'static str> {
        match self.prep.step(cx.now, |n| cx.params.get(n))? {
            Prepared::Ready => Ok(true),
            Prepared::Pending(cmds) => {
                send(cx, &cmds);
                Ok(false)
            }
        }
    }

    /// Armed and set up: the lift-off to `alt_m` begins.
    pub fn begin(&mut self, cx: &mut Cx, alt_m: f32) {
        send(cx, &prep::streams());
        self.lo = Some(Liftoff::new(
            cx.inputs.liftoff_trim,
            cx.inputs.liftoff_hover,
            alt_m,
            cx.now,
        ));
    }

    /// Stopped on the ground.
    pub fn stopped(&self) -> bool {
        self.lo.as_ref().is_some_and(|lo| lo.stopped().is_some())
    }

    /// The motors run on the ground: not lifted yet, or spinning down after a
    /// stop.
    pub fn on_ground(&self) -> bool {
        self.stopped() || self.lo.as_ref().is_some_and(Liftoff::on_ground)
    }

    /// Stop it on the ground: thrust to zero, then the disarm.
    pub fn stop(&mut self, why: Stop) {
        if let Some(lo) = self.lo.as_mut() {
            lo.stop(why);
        }
    }

    /// One tick of the lift-off: the frame it asks for, or the spin-down
    /// once it stopped.
    pub fn tick(&mut self, cx: &mut Cx) -> Lift {
        let inp = inputs(cx);
        let Some(lo) = self.lo.as_mut() else {
            return Lift::Lifting;
        };
        if cx.inputs.link_lost {
            lo.stop(Stop::Link);
        }
        let cmd = lo.step(&inp);
        if let Some(o) = lo.take_outcome() {
            cx.out.effect(Effect::LiftoffOutcome(o));
        }
        if let Some(stop) = lo.stopped() {
            return self.spindown(cx, stop, &inp);
        }
        match cmd {
            Some(Cmd::Attitude {
                roll,
                pitch,
                yaw,
                thrust,
            }) => cx.out.attitude_target(roll, pitch, yaw, thrust),
            Some(Cmd::Position { pos, vel, yaw }) => cx.out.position_moving(pos, vel, yaw),
            Some(Cmd::Land) => {
                super::set_mode(cx, super::land_mode(cx));
                return Lift::LostPosition(Stop::NoPosition.code());
            }
            None => {}
        }
        if lo.handed_over() {
            Lift::HandedOver
        } else {
            Lift::Lifting
        }
    }

    /// Thrust at zero at the attitude it has, then a forced disarm on
    /// confirmed ground contact, else the FC's Land, sent again until the FC
    /// has disarmed or left GUIDED.
    fn spindown(&mut self, cx: &mut Cx, stop: Stop, inp: &Inputs) -> Lift {
        let ground = self.lo.as_ref().is_some_and(|lo| lo.ground_contact(inp));
        let since = *self.stopped_ms.get_or_insert(cx.now);
        if self.disarm_ms.is_some() && !(cx.fc.armed && in_mode(cx, Mode::Guided)) {
            return Lift::Stopped(stop.code());
        }
        if self.disarm_ms.is_none() && cx.now.saturating_sub(since) < SPINDOWN_MS {
            if let Some(a) = inp.att {
                cx.out.attitude_target(a.roll, a.pitch, a.yaw, 0.0);
            }
            return Lift::Lifting;
        }
        if self
            .disarm_ms
            .is_some_and(|t| cx.now.saturating_sub(t) < DISARM_RESEND_MS)
        {
            return Lift::Lifting;
        }
        self.disarm_ms = Some(cx.now);
        tracing::warn!(reason = stop.code(), ground, "fc_setup_liftoff_stopped");
        if ground {
            cx.out.force_disarm();
        } else {
            super::set_mode(cx, super::land_mode(cx));
        }
        Lift::Lifting
    }
}

fn send(cx: &mut Cx, cmds: &[PrepCmd]) {
    for c in cmds {
        match *c {
            PrepCmd::ParamSet(name, v) => cx.params.set(name, v),
            PrepCmd::ParamRequest(name) => cx.params.read(name),
            PrepCmd::MessageInterval(id, hz) => cx.out.message_interval(id, hz),
        }
    }
}

/// What the FC reports this tick, in the lift-off's terms.
fn inputs(cx: &Cx) -> Inputs {
    let now = cx.now;
    let fresh = |t: u64| now.saturating_sub(t) < FRESH_MS;
    Inputs {
        now_ms: now,
        att: cx
            .fc
            .attitude
            .filter(|(_, t)| fresh(*t))
            .map(|(a, _)| Attitude {
                roll: a[0],
                pitch: a[1],
                yaw: a[2],
                yaw_rate: 0.0,
            }),
        local: cx
            .fc
            .local
            .filter(|(_, t)| fresh(*t))
            .map(|(l, _)| LocalPos {
                n: l[0],
                e: l[1],
                d: l[2],
                vn: l[3],
                ve: l[4],
                vd: l[5],
            }),
        i: cx.fc.loop_rates.fresh_i(now, FRESH_MS),
        motors: prep::motors(&cx.fc.loop_rates, |n| cx.params.get(n), now),
        agl: cx.fc.rangefinder_agl(now),
    }
}
