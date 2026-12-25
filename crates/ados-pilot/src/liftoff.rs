//! Steady take-off: an ArduPilot multirotor launch lifts off level even when
//! the airframe is not balanced.
//!
//! ArduPilot resets the rate-loop integrators every loop until a GUIDED or
//! AUTO take-off leaves the ground, so an airframe whose centre of gravity
//! sits off the thrust centre pivots on its skids as the thrust rises and
//! leaves the ground tilted. In GUIDED with an attitude target (with
//! `GUID_OPTIONS` bit 3 the target's thrust is thrust) the integrators stay
//! live on the ground once the motors spin, so the pilot runs the take-off
//! itself:
//!
//! 1. **Spool**: idle thrust at the resting attitude until every motor spins
//!    steadily; the resting attitude is captured (slope-aware).
//! 2. **Level**: with a learned trim, at half hover thrust, lean the
//!    attitude target toward it until the rate integrators hold it.
//! 3. **Find**: thrust fast to most of hover, then slowly on, level, until a
//!    side starts to unload (or, balanced, it lifts off). The thrust a side
//!    unloaded at is the unloading thrust.
//! 4. **Bracket**: at [`BRACKET_MARGIN`] of hover below the unloading
//!    thrust both skids stay loaded, so the attitude target can lean the
//!    rate-loop integrators to any value without the airframe moving. Each
//!    edge says which side of the trim the integrator was on (a side tilted
//!    up: too much). From a bound on one side the next value is
//!    [`BRACKET_STEP`] past it; between bounds on both sides it is their
//!    midpoint. After each wind the airframe settles level, then a probe
//!    ramps the thrust until a side unloads again. Bounds closer than
//!    [`BRACKET_TOL`] give the trim (their midpoint), on each axis that
//!    unloaded. A probe that lifts the airframe before a side unloads has
//!    the trim close enough: it climbs out at the commit's thrust.
//! 5. **Commit**: with the trim wound in, the thrust steps in
//!    [`COMMIT_RAMP_MS`] to [`COMMIT_STEP`] of hover above the unloading
//!    thrust (less, where the busiest motor would pass
//!    [`COMMIT_MOTOR`]), level, so the airframe leaves the ground before
//!    a small trim error can tip it. No lift-off in [`COMMIT_WAIT_MS`], or a
//!    tilt past [`COMMIT_TILT_DEG`], cuts the thrust and brackets again,
//!    once. Less than [`COMMIT_MIN`] of hover of motor headroom stops the
//!    launch: no climb margin. A tilt past [`HARD_DEG`] on the ground cuts
//!    the thrust to [`HARD_FRAC`] of hover; past [`ABORT_DEG`], or a motor
//!    held at the top of its range, stops the launch.
//! 6. **Climb**: level, clear of the ground, then a position target that
//!    starts where the airframe is and moving as it moves, climbing to the
//!    launch height.
//!
//! This module is the state machine only: [`Liftoff::step`] takes what the
//! FC reports and returns the frame to send. The pilot owns the I/O and the
//! operator's stops (`core/actions/liftoff.rs`); the FC setup and the
//! checks both launches share are in [`prep`].

mod bracket;
mod climb;
mod limits;
pub mod prep;
#[cfg(any(test, feature = "dst"))]
pub mod sim;
mod step;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;

use crate::airframe::{LiftoffOutcome, Trim};
use crate::fc::{Attitude, LocalPos};

use bracket::Bracket;
use limits::*;
pub use limits::{ABORT_DEG, EDGE_DEG, HARD_DEG, SATURATION, SPOOL_THRUST};

/// The FC parameters the lift-off reads or sets.
pub const PARAMS: &[&str] = &[
    "GUID_OPTIONS",
    "GCS_PID_MASK",
    "MOT_THST_HOVER",
    "MOT_PWM_MIN",
    "MOT_PWM_MAX",
    "FRAME_CLASS",
];
/// `GUID_OPTIONS` bit 3: SET_ATTITUDE_TARGET thrust is thrust.
pub use ados_protocol::mavlink::GUID_OPTIONS_THRUST;
/// `GCS_PID_MASK` bits 0 and 1: PID_TUNING for roll and pitch.
pub const GCS_PID_ROLL_PITCH: u32 = 0b11;

/// The pilot's side of a supervised launch: the FC set up for it before
/// arming, then the lift-off.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Supervision {
    /// The FC setup before arming.
    pub prep: prep::Prep,
    pub liftoff: Option<Liftoff>,
    /// The airframe's imbalance in operator words, added to a stop's detail.
    pub detail: Option<String>,
    /// When the pilot saw the lift-off stop, and when it last sent the
    /// disarm (or land) that ends it.
    pub stopped_ms: Option<u64>,
    pub disarm_ms: Option<u64>,
}

/// What the FC reports this tick.
#[derive(Debug, Clone, Copy, Default)]
pub struct Inputs {
    pub now_ms: u64,
    /// Fresh attitude, `None` while stale.
    pub att: Option<Attitude>,
    /// Fresh local position, `None` while stale.
    pub local: Option<LocalPos>,
    /// Fresh roll and pitch rate-loop I.
    pub i: Option<[f32; 2]>,
    /// The busiest motor's share of its output range and whether every motor
    /// spins steadily, `None` without fresh outputs.
    pub motors: Option<Motors>,
    /// A fresh downward rangefinder height, m.
    pub agl: Option<f32>,
}

/// The motor outputs, summarised.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Motors {
    /// The busiest motor's share of its range, 0..1.
    pub max: f32,
    /// The idlest motor's share of its range.
    pub min: f32,
    /// The spread between them, µs.
    pub spread_us: u16,
}

/// The frame to send.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cmd {
    /// SET_ATTITUDE_TARGET (rad, thrust 0..1).
    Attitude {
        roll: f32,
        pitch: f32,
        yaw: f32,
        thrust: f32,
    },
    /// A position plus velocity target, local NED.
    Position {
        pos: [f32; 3],
        vel: [f32; 3],
        yaw: f32,
    },
    /// The FC's own landing: the position was lost off the ground
    /// ([`Liftoff::lost_position`]).
    Land,
}

/// Why a lift-off stopped on the ground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// It tilted past [`ABORT_DEG`].
    Tipping,
    /// A motor stayed above [`SATURATION`].
    Saturated,
    /// The integrator wound past [`TRIM_MAX`] and a side still unloads.
    NoTrim,
    /// A side unloads and the FC sends no rate-loop data to bound the trim.
    NoRateData,
    /// The motors never spun steadily.
    Spool,
    /// The FC stopped reporting its attitude.
    FcLink,
    /// The FC stopped reporting its position.
    NoPosition,
    /// The operator's control link went silent.
    Link,
    /// The operator paused or stopped it.
    Operator,
    /// The ground phases ran past [`GROUND_TIMEOUT_MS`].
    Timeout,
}

impl Stop {
    /// The launch error code.
    pub fn code(self) -> &'static str {
        match self {
            Self::Tipping => "liftoff_tipping",
            Self::Saturated => "liftoff_saturated",
            Self::NoTrim => "liftoff_no_trim",
            Self::NoRateData => "liftoff_no_rate_data",
            Self::Spool => "liftoff_spool",
            Self::FcLink => "liftoff_fc_link",
            Self::NoPosition => "liftoff_no_position",
            Self::Link => "liftoff_link",
            Self::Operator => "liftoff_operator",
            Self::Timeout => "liftoff_timeout",
        }
    }

    /// Why, in the operator's words: the detail under "Take-off stopped",
    /// the spec's `refusal.liftoff_<code>` after its "Take-off stopped. ".
    pub fn text(self) -> &'static str {
        match self {
            Self::Tipping => "The drone started to tip. Motors off.",
            Self::Saturated => "No climb margin. Lighten the drone or rebalance it.",
            Self::NoTrim => {
                "Could not find the drone's balance. Check the battery and payload are secure."
            }
            Self::NoRateData => {
                "The flight controller sends no rate data to balance the drone with. Motors off."
            }
            Self::Spool => "The motors did not spin up.",
            Self::FcLink => "The flight controller stopped reporting.",
            Self::NoPosition => "The flight controller lost its position.",
            Self::Link => "The controller link was lost. Motors off.",
            Self::Operator => "Stopped by the operator. Motors off.",
            Self::Timeout => "Lift-off took too long. Motors off.",
        }
    }
}

/// The status line of a stopped take-off.
pub const STOPPED_TEXT: &str = "Take-off stopped";

/// A launch error the lift-off raised before it began, in the operator's
/// words.
pub fn error_text(code: &str) -> Option<&'static str> {
    match code {
        "liftoff_fc_params" => Some(
            "Take-off stopped. The flight controller did not take the steady take-off settings (GUID_OPTIONS, GCS_PID_MASK).",
        ),
        "liftoff_no_position" => {
            Some("Take-off stopped. The flight controller lost its position.")
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Spool {
        since: u64,
        steady: Option<u64>,
    },
    Level {
        since: u64,
    },
    /// Thrust rising level until a side unloads (or it lifts).
    Find,
    /// The bracket: winding the integrators to their next values at the
    /// bracket thrust, level there, then a probe ramp until a side unloads.
    Wind {
        since: u64,
    },
    Settle {
        since: u64,
    },
    Probe,
    /// The thrust step off the skids, from `from` to `to`.
    Commit {
        since: u64,
        from: f32,
        to: f32,
    },
    Climb {
        since: u64,
    },
    /// The position target: where it is (`ne`, height `zt`), the drift it
    /// still carries (`vne`, m/s) and its climb rate (`vz`, m/s up).
    Hold {
        ne: [f32; 2],
        zt: f32,
        vne: [f32; 2],
        vz: f32,
    },
    /// The position went away off the ground: the FC lands it.
    Lost,
    Stopped(Stop),
}

/// One supervised lift-off.
#[derive(Debug, Clone, PartialEq)]
pub struct Liftoff {
    phase: Phase,
    /// The take-off point and height goal, local NED.
    start: Option<LocalPos>,
    alt_m: f32,
    hover: f32,
    /// The trim it started with came from earlier flights.
    learned: bool,
    /// A learned trim still loading on each axis, and the side it leans to.
    target: [f32; 2],
    loading: [bool; 2],
    lean: [f32; 2],
    /// The trim search, and how many edges it has seen.
    bracket: Bracket,
    edges: u32,
    /// Since when the bracket has run without rate-loop data.
    blind_since: Option<u64>,
    /// Since when the FC has reported no position.
    no_local_since: Option<u64>,
    rest: Option<(f32, f32)>,
    yaw: f32,
    thrust: f32,
    tilt_deg: f32,
    began_ms: u64,
    last_ms: u64,
    /// The busiest motor seen on the ground, and since when it has been
    /// above [`SATURATION`].
    max_motor: f32,
    saturated_since: Option<u64>,
    /// The rangefinder height at rest, and whether it has left the ground.
    rest_agl: Option<f32>,
    lifted: bool,
    /// The rangefinder's readings over the last [`AGL_WINDOW_MS`].
    agl_window: VecDeque<(u64, f32)>,
    /// What it found at lift-off, taken once by the pilot.
    outcome: Option<LiftoffOutcome>,
}

impl Liftoff {
    /// A lift-off to `alt_m` above the take-off point, with the learned
    /// `trim` (`None`: it finds the trim on the ground) and the hover thrust
    /// `hover`.
    pub fn new(trim: Option<Trim>, hover: f32, alt_m: f32, now_ms: u64) -> Self {
        let target = trim.map_or([0.0; 2], |t| t.i);
        Self {
            phase: Phase::Spool {
                since: now_ms,
                steady: None,
            },
            start: None,
            alt_m,
            hover: hover.clamp(0.15, 0.8),
            learned: trim.is_some(),
            target,
            loading: target.map(|v| v.abs() > 0.01),
            // The integrators start from zero after arming.
            lean: target.map(f32::signum),
            bracket: Bracket::default(),
            edges: 0,
            blind_since: None,
            no_local_since: None,
            rest: None,
            yaw: 0.0,
            thrust: SPOOL_THRUST,
            tilt_deg: 0.0,
            began_ms: now_ms,
            last_ms: now_ms,
            max_motor: 0.0,
            saturated_since: None,
            rest_agl: None,
            lifted: false,
            agl_window: VecDeque::new(),
            outcome: None,
        }
    }

    /// The take-off point, local NED.
    pub fn start(&self) -> Option<LocalPos> {
        self.start
    }

    /// The rangefinder height now: the median of its readings over the last
    /// [`AGL_WINDOW_MS`] (at most [`AGL_WINDOW_MAX`]), `None` without any.
    fn agl_now(&self) -> Option<f32> {
        let mut buf = [0.0f32; AGL_WINDOW_MAX];
        let n = self.agl_window.len().min(AGL_WINDOW_MAX);
        if n == 0 {
            return None;
        }
        for (slot, &(_, a)) in buf.iter_mut().zip(self.agl_window.iter().rev()) {
            *slot = a;
        }
        let v = &mut buf[..n];
        v.sort_unstable_by(f32::total_cmp);
        Some(v[n / 2])
    }

    /// The rangefinder height at rest, once spooled.
    pub fn rest_agl(&self) -> Option<f32> {
        self.rest_agl
    }

    /// It has left the ground at some point.
    pub fn lifted_ever(&self) -> bool {
        self.lifted
    }

    /// Still on the ground: nothing has lifted yet.
    pub fn on_ground(&self) -> bool {
        matches!(
            self.phase,
            Phase::Spool { .. }
                | Phase::Level { .. }
                | Phase::Find
                | Phase::Wind { .. }
                | Phase::Settle { .. }
                | Phase::Probe
                | Phase::Commit { .. }
        )
    }

    /// Why it stopped, once it has.
    pub fn stopped(&self) -> Option<Stop> {
        match self.phase {
            Phase::Stopped(s) => Some(s),
            _ => None,
        }
    }

    /// Handed over to the position controller.
    pub fn handed_over(&self) -> bool {
        matches!(self.phase, Phase::Hold { .. })
    }

    /// The position was lost off the ground: the FC is landing it.
    pub fn lost_position(&self) -> bool {
        matches!(self.phase, Phase::Lost)
    }

    /// The FC's estimate stepped by `d` (north, east, down; an EKF position
    /// reset) while the airframe stayed put: the take-off point and the
    /// position target move with it.
    pub fn rebase(&mut self, d: [f32; 3]) {
        if let Some(s) = self.start.as_mut() {
            s.n += d[0];
            s.e += d[1];
            s.d += d[2];
        }
        if let Phase::Hold { ne, zt, .. } = &mut self.phase {
            *ne = [ne[0] + d[0], ne[1] + d[1]];
            *zt += d[2];
        }
    }

    /// What it found at lift-off or at a saturation stop, once.
    pub fn take_outcome(&mut self) -> Option<LiftoffOutcome> {
        self.outcome.take()
    }

    /// Stop on the ground (the operator, a lost link, the FC gone quiet).
    /// Does nothing once off the ground.
    pub fn stop(&mut self, why: Stop) {
        if self.on_ground() {
            self.phase = Phase::Stopped(why);
        }
    }

    fn outcome_now(&self, inp: &Inputs, saturated: bool) -> LiftoffOutcome {
        LiftoffOutcome {
            i: if saturated { None } else { inp.i },
            thrust: self.thrust,
            max_motor: self.max_motor,
            saturated,
        }
    }

    /// The surfaces' view: the status line and the longer detail.
    pub fn view(&self) -> ados_protocol::pilot::Liftoff {
        let (phase, text, detail) = match self.phase {
            Phase::Spool { .. } => (
                "spool",
                "Spinning up",
                "Motors at idle, checking they're steady".to_string(),
            ),
            Phase::Level { .. } => (
                "level",
                "Setting trim",
                "Loading this airframe's learned balance".to_string(),
            ),
            Phase::Find => ("find", "Lifting off", String::new()),
            Phase::Wind { .. } | Phase::Probe => {
                ("bracket", "Checking balance", "Adjusting trim".to_string())
            }
            Phase::Settle { .. } => (
                "settle",
                "Checking balance",
                "Holding the balance it found".to_string(),
            ),
            Phase::Commit { .. } => ("commit", "Lifting off", String::new()),
            Phase::Climb { .. } => ("climb", "Airborne", self.climbing_to()),
            Phase::Hold { .. } => ("done", "Airborne", self.climbing_to()),
            Phase::Lost => (
                "lost",
                "Landing",
                "The flight controller lost its position. It is landing the drone.".to_string(),
            ),
            Phase::Stopped(s) => ("stopped", STOPPED_TEXT, s.text().to_string()),
        };
        ados_protocol::pilot::Liftoff {
            phase: phase.into(),
            text: text.into(),
            detail,
            trim: if self.learned { "learned" } else { "probe" }.into(),
            tilt_deg: f64::from((self.tilt_deg * 10.0).round() / 10.0),
        }
    }

    fn climbing_to(&self) -> String {
        let h = (self.alt_m * 10.0).round() / 10.0;
        if h.fract() == 0.0 {
            format!("Climbing to {h:.0} m")
        } else {
            format!("Climbing to {h:.1} m")
        }
    }
}
