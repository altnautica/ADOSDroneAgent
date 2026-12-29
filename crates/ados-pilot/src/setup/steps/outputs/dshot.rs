//! Reversing a motor in software on a DShot ESC.
//!
//! ArduPilot sends the reverse command for the outputs in `SERVO_BLH_RVMASK`
//! at boot, and only to an ESC type it knows (`SERVO_DSHOT_ESC`; 0, the
//! default, sends nothing). The reversal is therefore never assumed: after the
//! reboot every changed motor spins again, and one that still turns the wrong
//! way has two of its wires swapped instead.

use super::*;

/// `MOT_PWM_TYPE` values that are DShot (150 to 1200).
const DSHOT: std::ops::RangeInclusive<f32> = 4.0..=7.0;
const ESC_TYPE: &str = "SERVO_DSHOT_ESC";
const REVERSE_MASK: &str = "SERVO_BLH_RVMASK";
/// `SERVO_DSHOT_ESC` for BLHeli_32, AM32 and KISS, and for BLHeli_S and
/// Bluejay.
pub(super) const ESC_BLHELI32: f32 = 1.0;
pub(super) const ESC_BLHELI_S: f32 = 2.0;

/// What the operator said the ESCs run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Esc {
    Known,
    /// Nothing ArduPilot can command.
    Other,
}

/// How a motor that turns the wrong way is fixed.
enum Fix {
    /// Reverse this output channel in software.
    Reverse(u8),
    /// The same, once the operator named the ESC type.
    AskEsc,
    SwapWires,
}

impl Outputs {
    fn fix_for(&self, cx: &Cx, def: &MotorDef, px4: bool) -> Fix {
        let pwm = cx.params.get(&format!("{}_PWM_TYPE", cx.adapter.mot()));
        let dshot = pwm.is_some_and(|t| DSHOT.contains(&t));
        let (false, true, Some(ch), Some(esc)) = (
            px4,
            dshot,
            channel_of(cx, 32 + def.num),
            cx.params.get(ESC_TYPE),
        ) else {
            return Fix::SwapWires;
        };
        match self.esc {
            Some(Esc::Known) => Fix::Reverse(ch),
            Some(Esc::Other) => Fix::SwapWires,
            None if esc > 0.0 => Fix::Reverse(ch),
            None => Fix::AskEsc,
        }
    }

    /// The motor under test turns the wrong way.
    pub(super) fn wrong_direction(&mut self, cx: &mut Cx) -> Result<(), ActErr> {
        let Some(Item::Motor { def, px4, .. }) = self.items.get(self.idx).cloned() else {
            return Err("bad_state");
        };
        if self.rechecking {
            // The ESC did not take the reversal. The mask goes back: a motor
            // whose wires are swapped must not be reversed as well.
            if let Some(ch) = channel_of(cx, 32 + def.num) {
                flip_mask(cx, ch);
            }
            self.reversed_dshot.retain(|s| *s != def.num);
            self.swap.push(def.num);
            self.next(cx);
            return Ok(());
        }
        match self.fix_for(cx, &def, px4) {
            Fix::Reverse(ch) => {
                flip_mask(cx, ch);
                let bit = 1u32 << (ch - 1);
                if cx.params.get("SERVO_BLH_AUTO").is_some_and(|v| v == 0.0)
                    && cx.params.get("SERVO_BLH_MASK").unwrap_or(0.0) as u32 & bit == 0
                {
                    cx.params.set("SERVO_BLH_AUTO", 1.0);
                }
                self.reversed_dshot.push(def.num);
                self.recheck.extend(self.items.get(self.idx).cloned());
                self.next(cx);
            }
            Fix::AskEsc => {
                self.ask = Ask::Esc;
                self.core
                    .set_live("question_key", "setup.question.dshot_esc");
                self.core.wait_user(vec![
                    Action::primary("esc_blheli32"),
                    Action::secondary("esc_blheli_s"),
                    Action::secondary("esc_other"),
                ]);
            }
            Fix::SwapWires => {
                self.swap.push(def.num);
                self.next(cx);
            }
        }
        Ok(())
    }

    /// The operator named the ESC type (`None`: none of the known ones).
    pub(super) fn esc_answered(&mut self, cx: &mut Cx, kind: Option<f32>) -> Result<(), ActErr> {
        self.esc = Some(match kind {
            Some(v) => {
                cx.params.set(ESC_TYPE, v);
                Esc::Known
            }
            None => Esc::Other,
        });
        self.wrong_direction(cx)
    }

    /// The FC is back from the reboot that applied the reversals: the changed
    /// motors spin again, and only a "yes" on the direction finishes them.
    pub(super) fn begin_recheck(&mut self, cx: &Cx) {
        self.items = std::mem::take(&mut self.recheck);
        self.idx = 0;
        self.rechecking = true;
        self.core.phase_key = Some("recheck".into());
        self.ready(cx);
    }
}

/// Flips the reversal of output channel `ch` (1-based).
fn flip_mask(cx: &mut Cx, ch: u8) {
    let mask = cx.params.get(REVERSE_MASK).unwrap_or(0.0) as u32;
    cx.params
        .set(REVERSE_MASK, (mask ^ (1u32 << (ch - 1))) as f32);
}
