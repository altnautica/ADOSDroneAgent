//! What the learned trim says about the airframe's balance: the
//! centre-of-gravity offset behind it, the `airframe_balance` readiness row
//! and the operator's words for both.

use ados_protocol::pilot::{Readiness, Severity};

use super::Airframe;
use crate::fc::FcState;

/// Warn from this estimated centre-of-gravity offset (mm)…
const WARN_MM: f32 = 15.0;
/// …or, without the rotor geometry, from this share of the rate loop's
/// authority held as trim.
const WARN_AUTHORITY: f32 = 0.25;
/// Block below this motor headroom in steady hover: too little left to climb
/// and steer.
pub const BLOCK_HEADROOM: f32 = 0.10;
/// Motor radius (centre to motor axis) per propeller diameter when the
/// airframe's outer radius is not set: the usual quad spacing, motors about
/// 1.4 propeller diameters apart (0.25 m arms on 10" props).
const ARM_PER_PROP: f32 = 0.98;
const M_PER_IN: f32 = 0.0254;

/// The balance row while nothing is learned yet, and once balanced.
pub const BALANCE_LEARNING: &str = "Balance: learning. Learned after the first steady hover.";
pub const BALANCE_OK: &str = "Balance: OK.";

impl Airframe {
    /// The imbalance as the balance row reads it ("Balance: nose-heavy. Off
    /// by about 35 mm. Move the battery back."), `None` while balanced or
    /// nothing is learned.
    pub fn imbalance_text(&self, fc: &FcState) -> Option<String> {
        let (row, detail) = self.learned_imbalance(fc)?;
        Some(format!("Balance: {row}. {detail}"))
    }

    fn learned_imbalance(&self, fc: &FcState) -> Option<(String, String)> {
        let t = self.rec.trim?;
        let hover = Some(t.hover_thr)
            .filter(|h| *h > 0.0)
            .or_else(|| fc.params.get("MOT_THST_HOVER").copied())?;
        self.imbalance(fc, t.i, hover)
    }

    /// The `airframe_balance` readiness row on an ArduPilot multirotor
    /// (`None` on anything else). Block while the last lift-off on this FC
    /// stopped for a saturated motor or the steady-hover headroom is under
    /// [`BLOCK_HEADROOM`]; a failing Warn while it is out of balance; a
    /// passing row while it is learning or balanced.
    pub fn readiness(&self, fc: &FcState) -> Option<Readiness> {
        if fc.firmware != Some(crate::fc_profile::Firmware::Ardupilot)
            || fc.vehicle_class() != ados_protocol::pilot::VehicleClass::Multirotor
        {
            return None;
        }
        let row = |ok, severity, msg: String| Readiness {
            id: "airframe_balance".into(),
            ok,
            severity,
            msg,
            params: Vec::new(),
            fix: None,
        };
        #[cfg(test)]
        if self.force_healthy {
            return Some(row(true, Severity::Warn, BALANCE_OK.into()));
        }
        if self.rec.saturated {
            return Some(row(
                false,
                Severity::Block,
                no_margin_text(self.rec.stop_motor, false),
            ));
        }
        if let Some(h) = self.headroom().filter(|h| *h < BLOCK_HEADROOM) {
            return Some(row(false, Severity::Block, no_margin_text(1.0 - h, true)));
        }
        if let Some(t) = self.imbalance_text(fc) {
            return Some(row(false, Severity::Warn, t));
        }
        let learned = self.rec.trim.is_some_and(|t| t.samples > 0);
        Some(row(
            true,
            Severity::Warn,
            if learned {
                BALANCE_OK
            } else {
                BALANCE_LEARNING
            }
            .into(),
        ))
    }

    /// The imbalance the roll and pitch integrators `i` hold at thrust
    /// `thrust`, as sentences for a take-off stop's detail ("Nose-heavy.
    /// Off by about 35 mm. Move the battery back."), `None` while within
    /// the balance tolerance. A quad X or + with a known propeller size
    /// reads the centre-of-gravity offset in mm; any other airframe the
    /// share of the rate loop's authority ("Uneven. Using 30 % of the
    /// control margin to stay level.").
    pub fn imbalance_words(&self, fc: &FcState, i: [f32; 2], thrust: f32) -> Option<String> {
        let (row, detail) = self.imbalance(fc, i, thrust)?;
        let mut c = row.chars();
        let first = c.next()?.to_uppercase();
        Some(format!("{first}{}. {detail}", c.as_str()))
    }

    /// The balance row's state ("nose-heavy", "uneven") and its detail.
    fn imbalance(&self, fc: &FcState, i: [f32; 2], thrust: f32) -> Option<(String, String)> {
        match self.half_spacing_m(fc) {
            Some(r) if thrust > 0.0 => {
                let (x, y) = cg_offset_m(i, thrust, r);
                words_mm(x, y)
            }
            _ => words_authority(i),
        }
    }

    /// The rotor half-spacing the pitch and roll integrators act through:
    /// the motor radius over √2 on a quad X, over 2 on a quad + (two motors
    /// per axis at the full radius, against four at the half-spacing).
    fn half_spacing_m(&self, fc: &FcState) -> Option<f32> {
        let layout = quad_layout(fc)?;
        let d = self.prop_in? * M_PER_IN;
        let arm = match self.tip_radius_m {
            Some(t) if t > d => t - d / 2.0,
            _ => ARM_PER_PROP * d,
        };
        Some(match layout {
            Quad::X => arm * std::f32::consts::FRAC_1_SQRT_2,
            Quad::Plus => arm / 2.0,
        })
    }
}

/// The Block text: the busiest motor at `motor` (0..1) in steady hover
/// (`hover`) or at the take-off that stopped.
pub fn no_margin_text(motor: f32, hover: bool) -> String {
    format!(
        "Can't take off: no climb margin. Motors at {} % {}. Lighten the drone or rebalance it.",
        (motor.clamp(0.0, 1.0) * 100.0).round(),
        if hover { "in hover" } else { "at take-off" }
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Quad {
    X,
    Plus,
}

/// A quad X or + (`FRAME_CLASS` 1; `FRAME_TYPE` 0 plus, 1/12/13/14/18 the
/// X layouts with their motor orders), `None` for anything else or while
/// the parameters are unread.
fn quad_layout(fc: &FcState) -> Option<Quad> {
    let p = |n: &str| fc.params.get(n).map(|v| *v as i32);
    if p("FRAME_CLASS")? != 1 {
        return None;
    }
    match p("FRAME_TYPE")? {
        0 => Some(Quad::Plus),
        1 | 12 | 13 | 14 | 18 => Some(Quad::X),
        _ => None,
    }
}

/// The centre-of-gravity offset `(x forward, y right)` in metres from the
/// hover integrators: the rate loop holds the torque of the offset weight,
/// x = I_pitch·r / (2·T_hover), y = −I_roll·r / (2·T_hover).
fn cg_offset_m(i: [f32; 2], thrust: f32, r: f32) -> (f32, f32) {
    (i[1] * r / (2.0 * thrust), -i[0] * r / (2.0 * thrust))
}

/// The heavy sides and where the battery moves, for an offset `(x forward,
/// y right)`: each axis carrying at least 40 % of the larger one.
fn sides(x: f32, y: f32) -> (Vec<&'static str>, Vec<&'static str>) {
    let big = x.abs().max(y.abs());
    let mut heavy = Vec::new();
    let mut fix = Vec::new();
    if x.abs() >= 0.4 * big {
        heavy.push(if x > 0.0 { "nose-heavy" } else { "tail-heavy" });
        fix.push(if x > 0.0 { "back" } else { "forward" });
    }
    if y.abs() >= 0.4 * big {
        heavy.push(if y > 0.0 { "right-heavy" } else { "left-heavy" });
        fix.push(if y > 0.0 { "left" } else { "right" });
    }
    (heavy, fix)
}

/// Rounded to the nearest 5.
fn round5(v: f32) -> u32 {
    ((v / 5.0).round() * 5.0) as u32
}

fn words_mm(x: f32, y: f32) -> Option<(String, String)> {
    let mm = x.hypot(y) * 1000.0;
    if mm < WARN_MM {
        return None;
    }
    let (heavy, fix) = sides(x, y);
    Some((
        heavy.join(" and "),
        format!(
            "Off by about {} mm. Move the battery {}.",
            round5(mm),
            fix.join(" and ")
        ),
    ))
}

fn words_authority(i: [f32; 2]) -> Option<(String, String)> {
    let big = i[0].abs().max(i[1].abs());
    if big <= WARN_AUTHORITY {
        return None;
    }
    Some((
        "uneven".into(),
        format!(
            "Using {} % of the control margin to stay level.",
            round5(big * 100.0)
        ),
    ))
}
