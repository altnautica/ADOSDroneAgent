//! The lift-off's thresholds, rates and times.

/// Idle thrust while the motors spool.
pub const SPOOL_THRUST: f32 = 0.02;
/// The motors must spin steadily this long.
pub(super) const SPOOL_STEADY_MS: u64 = 500;
/// Without motor outputs, the spool is assumed done this long after it
/// began (ArduPilot's 2 s arming delay plus the spool-up).
pub(super) const SPOOL_BLIND_MS: u64 = 3000;
pub(super) const SPOOL_TIMEOUT_MS: u64 = 8000;
/// Spinning: every motor this far above its minimum, as a share of range.
pub(super) const SPOOL_MIN_FRAC: f32 = 0.05;
/// …and within this many µs of each other.
pub(super) const SPOOL_SPREAD_US: u16 = 15;
/// Thrust while a learned trim loads, as a share of hover.
pub(super) const LOAD_FRAC: f32 = 0.5;
/// The attitude target's lean toward the trim while it loads, degrees.
pub(super) const LOAD_LEAN_DEG: f32 = 8.0;
/// A load that has not reached its target by then ramps anyway.
pub(super) const LOAD_TIMEOUT_MS: u64 = 8000;
/// The find ramp: fast to this share of hover in [`FAST_S`]. Below it no
/// airframe the balance check lets fly unloads a skid.
pub(super) const K_FAST: f32 = 0.7;
pub(super) const FAST_S: f32 = 0.5;
/// Then the thrust rises by this share of hover per second while the
/// airframe sits level, until a side unloads or it lifts, up to
/// [`THRUST_MAX`]. The hover estimate only paces the ramp: an untuned
/// `MOT_THST_HOVER` can be well short of the airframe's.
pub(super) const EDGE_RATE: f32 = 0.15;
pub(super) const THRUST_MAX: f32 = 0.9;
/// A side has started to unload: tilted this far from rest on its axis.
pub const EDGE_DEG: f32 = 0.5;
/// The bracket holds the thrust this share of hover below the highest
/// thrust a side unloaded at, so both skids are loaded while it winds.
/// Hover here is the estimate, or the highest unloading thrust where that
/// is higher (an untuned `MOT_THST_HOVER` reads well short).
pub(super) const BRACKET_MARGIN: f32 = 0.12;
/// From a trim bound on one side only, the next integrator tried is this
/// far past it; each further edge on the same side halves the step (the
/// edges come closer to lift-off as the integrator nears the trim), down
/// to [`BRACKET_STEP_MIN`].
pub(super) const BRACKET_STEP: f32 = 0.15;
pub(super) const BRACKET_STEP_MIN: f32 = 0.02;
/// A tilt back under this share of [`EDGE_DEG`] has settled: the next tilt
/// past [`EDGE_DEG`] is a new edge.
pub(super) const SETTLED_FRAC: f32 = 0.8;
/// The commit's thrust keeps the busiest motor under this share of its
/// range (the ground stop is [`SATURATION`]).
pub(super) const COMMIT_MOTOR: f32 = 0.92;
/// After an edge the thrust drops and the airframe falls back onto its
/// skids and bounces past rest: no new edge counts for this long.
pub(super) const EDGE_QUIET_MS: u64 = 1000;
/// A side unloading while the airframe already rises this fast (m/s) is
/// the lift-off starting, not a trim error: it commits.
pub(super) const RISING_VZ_MPS: f32 = 0.05;
/// The trim is known once its bounds on an axis are this close; the
/// bracket's midpoint is the trim.
pub(super) const BRACKET_TOL: f32 = 0.03;
/// More turns of an axis's edge from one side to the other than this, or
/// more edges in all than [`MAX_EDGES`], and the bracket gives up.
pub(super) const MAX_REVERSALS: u32 = 8;
pub(super) const MAX_EDGES: u32 = 16;
/// The attitude target's lean while it winds the rate-loop integrator to
/// the bracket's next value: proportional to what is left (rad per unit of
/// integrator), at most the axis's lean, which starts at
/// [`EDGE_LEAN_DEG`] and halves each time that axis's edge turns round.
pub(super) const WIND_K: f32 = 0.5;
pub(super) const EDGE_LEAN_DEG: f32 = 6.0;
pub(super) const LEAN_MIN_DEG: f32 = 1.0;
/// Wound once within this of the value it winds to.
pub(super) const WIND_TOL: f32 = 0.004;
/// A wind that has not got there by then is probed anyway.
pub(super) const WIND_TIMEOUT_MS: u64 = 8000;
/// Level at the bracket thrust this long, back on both skids, before the
/// probe ramps (at [`EDGE_RATE`], until a side unloads or it lifts).
pub(super) const SETTLE_MS: u64 = 500;
/// The commit: a thrust step to this share of hover above the highest
/// unloading thrust, in [`COMMIT_RAMP_MS`], bounded by the busiest motor
/// reaching [`COMMIT_MOTOR`]. With less than [`COMMIT_MIN`] of hover
/// left above the unloading thrust the launch stops: no climb margin.
pub(super) const COMMIT_STEP: f32 = 0.25;
pub(super) const COMMIT_MIN: f32 = 0.05;
pub(super) const COMMIT_RAMP_MS: u64 = 60;
/// No lift-off this long after the commit began, or a tilt past
/// [`COMMIT_TILT_DEG`], cuts the thrust and brackets again, once.
pub(super) const COMMIT_WAIT_MS: u64 = 800;
pub(super) const COMMIT_TILT_DEG: f32 = 3.0;
pub(super) const COMMIT_RETRIES: u32 = 1;
/// The busiest motor's output rises by this share of its range per unit of
/// thrust until a probe has measured it.
pub(super) const MOTOR_SLOPE: f32 = 1.0;
/// A tilt past this cuts the thrust to [`HARD_FRAC`] of hover.
pub const HARD_DEG: f32 = 2.5;
pub(super) const HARD_FRAC: f32 = 0.3;
/// An integrator bound past this: the trim is beyond what the rate loop
/// can hold.
pub(super) const TRIM_MAX: f32 = 0.45;
/// Bracketing without rate-loop data for this long stops the launch:
/// nothing tells where the integrator is.
pub(super) const NO_RATE_MS: u64 = 1000;
/// A tilt on the skids past this from rest stops the launch. The airframe
/// must still be able to fall back onto its skids once the motors stop: a
/// 50 mm nose-heavy quad stopped at 10.9° rolled over.
pub const ABORT_DEG: f32 = 6.0;
/// A motor above this share of its output range for [`SATURATION_MS`]
/// before lift-off stops the launch: at ArduPilot's default spin range and
/// thrust curve that is 95 % of the motor's thrust, with nothing left to
/// climb and steer. A 40 mm offset on a 2.2 kg quad peaks near 0.90 on
/// its skids; a 50 mm one reaches the top of the range.
pub const SATURATION: f32 = 0.925;
pub(super) const SATURATION_MS: u64 = 150;
/// Once handed over, the climb stops speeding up while the busiest motor
/// is above this share of its range, and slows instead.
pub(super) const CLIMB_SATURATION: f32 = 0.9;
/// Off the ground: risen this far, or climbing this fast (m, m/s). With a
/// downward rangefinder the rise is the rangefinder's alone: the FC's
/// height estimate creeps while the airframe rocks on its skids finding its
/// trim (0.08 m in 2 s on the bench), and taking that for a lift-off hands
/// a grounded airframe to the position controller.
pub(super) const LIFT_RISE_M: f32 = 0.08;
pub(super) const LIFT_VZ_MPS: f32 = 0.25;
/// The rangefinder height is the median of its readings over this long, so
/// its noise (±0.07 m on the bench) is not a rise.
pub(super) const AGL_WINDOW_MS: u64 = 500;
/// …of at most this many readings, the newest kept.
pub(super) const AGL_WINDOW_MAX: usize = 64;
/// Clear of the ground: hand over to the position controller at this rise,
/// after this long, or once tilted this far.
pub(super) const HANDOVER_RISE_M: f32 = 0.12;
pub(super) const CLIMB_MAX_MS: u64 = 800;
pub(super) const CLIMB_TILT_DEG: f32 = 15.0;
/// The position target climbs at up to this rate, slowing into the launch
/// height. At the hand-over it starts from the climb rate the airframe has
/// and speeds up at [`CLIMB_ACCEL_MPS2`], so the position controller is
/// never asked for a step.
pub(super) const CLIMB_MPS: f32 = 0.5;
pub(super) const CLIMB_ACCEL_MPS2: f32 = 0.25;
pub(super) const CLIMB_DECEL_MPS2: f32 = 0.5;
/// The slowest climb a saturating motor eases the target back to.
pub(super) const CLIMB_MIN_MPS: f32 = 0.15;
/// At the hand-over the horizontal target starts at the airframe's own
/// drift and eases it to rest at this deceleration, so the position
/// controller answers with a small lean rather than a jump.
pub(super) const DRIFT_DECEL_MPS2: f32 = 0.5;
/// No position for this long, on top of the half second the last one counts
/// as fresh (1 s in all), and the FC's own landing takes over off the ground;
/// on the ground the lift-off stops.
pub(super) const POSITION_LOST_MS: u64 = 500;
/// The ground phases give up after this long.
pub(super) const GROUND_TIMEOUT_MS: u64 = 60_000;
