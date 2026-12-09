//! Edge-triggered switch actions: arm/disarm on the arm switch, a held
//! emergency stop, return home and pause. A settings change or a pad reopen
//! calls [`RcSwitches::reset`].

use super::{rc_spec, RcSettings, RC_CHANNELS};

/// One pilot action fired by a switch edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RcAction {
    pub name: &'static str,
    pub held_ms: u64,
}

/// One tick's actions, in fire order, and the arm block after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RcTick {
    pub actions: Vec<RcAction>,
    pub arm_block: Option<&'static str>,
}

pub const ARM_SWITCH_ON_AT_CONNECT: &str = "arm_switch_on_at_connect";
pub const THROTTLE_NOT_CENTRED: &str = "throttle_not_centred";

#[derive(Debug, Clone, Copy, Default)]
struct SwitchState {
    arm: bool,
    kill: bool,
    rth: bool,
    pause: bool,
}

#[derive(Debug, Default)]
pub struct RcSwitches {
    prev: Option<SwitchState>,
    arm_block: Option<&'static str>,
    kill_on_at: Option<u64>,
    kill_fired: bool,
}

impl RcSwitches {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn tick(
        &mut self,
        ch: &[f32; RC_CHANNELS],
        thr: f32,
        s: &RcSettings,
        kill_hold_ms: u64,
        now_ms: u64,
    ) -> RcTick {
        let above = rc_spec().conditioning.switch_on_above;
        let on = |n: Option<u8>| {
            n.and_then(|n| ch.get(usize::from(n).checked_sub(1)?))
                .is_some_and(|v| *v > above)
        };
        let cur = SwitchState {
            arm: on(s.arm_channel),
            kill: on(s.kill_channel),
            rth: on(s.rth_channel),
            pause: on(s.pause_channel),
        };
        let mut actions = Vec::new();
        let Some(prev) = self.prev.replace(cur) else {
            if cur.arm {
                self.arm_block = Some(ARM_SWITCH_ON_AT_CONNECT);
            }
            return RcTick {
                actions,
                arm_block: self.arm_block,
            };
        };

        if cur.kill {
            if !prev.kill {
                self.kill_on_at = Some(now_ms);
                self.kill_fired = false;
            }
            if let Some(at) = self.kill_on_at {
                let held = now_ms.saturating_sub(at);
                if !self.kill_fired && held >= kill_hold_ms {
                    actions.push(RcAction {
                        name: "kill",
                        held_ms: held,
                    });
                    self.kill_fired = true;
                }
            }
        } else {
            self.kill_on_at = None;
            self.kill_fired = false;
        }

        let edge = |name| RcAction { name, held_ms: 0 };
        if prev.arm && !cur.arm {
            actions.push(edge("disarm"));
            self.arm_block = None;
        }
        if !prev.arm && cur.arm && self.arm_block != Some(ARM_SWITCH_ON_AT_CONNECT) {
            if thr == 0.0 {
                actions.push(edge("arm"));
                self.arm_block = None;
            } else {
                self.arm_block = Some(THROTTLE_NOT_CENTRED);
            }
        }
        if !prev.rth && cur.rth {
            actions.push(edge("rth"));
        }
        if prev.rth && !cur.rth {
            actions.push(edge("pause"));
        }
        if !prev.pause && cur.pause {
            actions.push(edge("pause"));
        }

        RcTick {
            actions,
            arm_block: self.arm_block,
        }
    }
}
