//! The trim search: what each unloading edge says about the trim, and the
//! thrust step off the skids once it is known.

use super::*;

/// What the bracket knows about the trim, per axis (roll, pitch).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bracket {
    /// Integrators a side unloaded at, too low (`lo`) or too high (`hi`):
    /// the trim lies between.
    pub(super) lo: [Option<f32>; 2],
    pub(super) hi: [Option<f32>; 2],
    /// The integrator each axis winds to next (`None`: left where it is).
    pub(super) goal: [Option<f32>; 2],
    /// Each axis's lean cap (degrees), the side its last edge was on, and
    /// how many edges in a row it has had on that side.
    pub(super) lean_deg: [f32; 2],
    pub(super) side: [f32; 2],
    pub(super) same: [u32; 2],
    /// The highest thrust a side unloaded at, and the thrust it winds at.
    pub(super) t_u: f32,
    pub(super) t_b: f32,
    /// The busiest motor's rise per unit of thrust, once a probe measured
    /// it, and where the running probe began (thrust, busiest motor).
    pub(super) slope: Option<f32>,
    pub(super) probe_from: Option<(f32, f32)>,
    /// A new edge counts once the tilt has settled since the last one.
    pub(super) armed: bool,
    /// No edge counts before this time (the bounce after one).
    pub(super) quiet_until: u64,
    /// Edges that turned an axis round, and commits that cut and bracketed
    /// again.
    pub(super) reversals: u32,
    pub(super) commits: u32,
}

impl Default for Bracket {
    fn default() -> Self {
        Self {
            lo: [None; 2],
            hi: [None; 2],
            goal: [None; 2],
            lean_deg: [EDGE_LEAN_DEG; 2],
            side: [0.0; 2],
            same: [0; 2],
            t_u: 0.0,
            t_b: 0.0,
            slope: None,
            probe_from: None,
            armed: true,
            quiet_until: 0,
            reversals: 0,
            commits: 0,
        }
    }
}

impl Bracket {
    /// The trim is known on `ax`: bounds on both sides, close enough.
    pub(super) fn converged(&self, ax: usize) -> bool {
        matches!((self.lo[ax], self.hi[ax]), (Some(l), Some(h)) if h - l <= BRACKET_TOL)
    }

    /// Every axis that has unloaded is converged.
    pub(super) fn done(&self) -> bool {
        let seen = |ax: usize| self.lo[ax].is_some() || self.hi[ax].is_some();
        (0..2).any(seen) && (0..2).all(|ax| !seen(ax) || self.converged(ax))
    }

    /// The integrator `ax` winds to next: the bounds' midpoint, else a step
    /// past the one bound. `None` past [`TRIM_MAX`].
    pub(super) fn next(&self, ax: usize) -> Option<f32> {
        let halvings = self.same[ax].saturating_sub(2).min(8);
        let step = (BRACKET_STEP / (1u32 << halvings) as f32).max(BRACKET_STEP_MIN);
        let v = match (self.lo[ax], self.hi[ax]) {
            (Some(l), Some(h)) => 0.5 * (l + h),
            (Some(l), None) => l + step,
            (None, Some(h)) => h - step,
            (None, None) => return self.goal[ax],
        };
        let beyond = self.lo[ax].is_some_and(|l| l >= TRIM_MAX)
            || self.hi[ax].is_some_and(|h| h <= -TRIM_MAX);
        (!beyond).then(|| v.clamp(-TRIM_MAX, TRIM_MAX))
    }

    /// Hover for the bracket's margins: the estimate, at least the highest
    /// unloading thrust.
    pub(super) fn hover_ref(&self, hover: f32) -> f32 {
        hover.max(self.t_u)
    }

    /// The thrust it winds at, below the highest unloading thrust.
    pub(super) fn rebase(&mut self, hover: f32) {
        self.t_b = (self.t_u - BRACKET_MARGIN * self.hover_ref(hover)).max(HARD_FRAC * hover);
    }
}

impl Liftoff {
    /// A side has unloaded: a new edge once the tilt settled since the last
    /// and the bounce after it has passed.
    pub(super) fn edge_seen(&mut self, tilt: [f32; 2], now: u64) -> bool {
        if now < self.bracket.quiet_until {
            return false;
        }
        if !self.bracket.armed {
            self.bracket.armed = self.tilt_deg < SETTLED_FRAC * EDGE_DEG;
            return false;
        }
        tilt.iter().any(|t| t.abs() > EDGE_DEG)
    }

    /// The FC's climb rate says the airframe is rising.
    pub(super) fn rising(inp: &Inputs) -> bool {
        inp.local.is_some_and(|l| l.vd < -RISING_VZ_MPS)
    }

    /// A side unloads as the airframe starts to rise: the trim is close and
    /// the lift-off has begun, so it commits rather than dropping back.
    pub(super) fn rising_commit(&mut self, inp: &Inputs, now: u64) -> Option<Cmd> {
        self.bracket.t_u = self.bracket.t_u.max(self.thrust);
        self.start_commit(inp, now)
    }

    /// Without rate-loop data for [`NO_RATE_MS`] the bracket stops.
    pub(super) fn blind(&mut self, inp: &Inputs, now: u64) -> Option<Stop> {
        if inp.i.is_some() {
            self.blind_since = None;
            return None;
        }
        let since = *self.blind_since.get_or_insert(now);
        (now.saturating_sub(since) >= NO_RATE_MS).then_some(Stop::NoRateData)
    }

    /// The thrust back to the bracket thrust (cut past [`HARD_DEG`]).
    pub(super) fn toward_bracket_thrust(&mut self, dt: f32) {
        let hover = self.hover;
        let t_b = self.bracket.t_b;
        if self.tilt_deg > HARD_DEG {
            self.thrust = self.thrust.min(HARD_FRAC * hover);
        } else if self.thrust > t_b {
            self.thrust = t_b;
        } else {
            self.thrust = (self.thrust + dt * K_FAST * hover / FAST_S).min(t_b);
        }
    }

    /// A side unloaded at the integrators `i`: the trim lies below an axis
    /// tilted up (positive) and above one tilted down. Sets each bounded
    /// axis's next integrator; `NoTrim` once a bound is past [`TRIM_MAX`].
    pub(super) fn bound(&mut self, i: [f32; 2], tilt: [f32; 2]) -> Option<Stop> {
        let b = &mut self.bracket;
        for ax in 0..2 {
            let t = tilt[ax];
            if t.abs() <= EDGE_DEG {
                continue;
            }
            let (s, iv) = (t.signum(), i[ax]);
            if s > 0.0 {
                b.hi[ax] = Some(b.hi[ax].map_or(iv, |h| h.min(iv)));
                if b.lo[ax].is_some_and(|l| l >= iv) {
                    b.lo[ax] = None;
                }
            } else {
                b.lo[ax] = Some(b.lo[ax].map_or(iv, |l| l.max(iv)));
                if b.hi[ax].is_some_and(|h| h <= iv) {
                    b.hi[ax] = None;
                }
            }
            if b.side[ax] != 0.0 && b.side[ax] != s {
                b.lean_deg[ax] = (0.5 * b.lean_deg[ax]).max(LEAN_MIN_DEG);
                b.reversals += 1;
                b.same[ax] = 0;
            }
            b.side[ax] = s;
            b.same[ax] += 1;
        }
        if b.reversals > MAX_REVERSALS {
            return Some(Stop::NoTrim);
        }
        for ax in 0..2 {
            if b.lo[ax].is_some() || b.hi[ax].is_some() {
                match b.next(ax) {
                    Some(g) => b.goal[ax] = Some(g),
                    None => return Some(Stop::NoTrim),
                }
            }
        }
        None
    }

    /// An edge: the thrust drops back to the bracket thrust, below the
    /// highest unloading thrust, and the integrators wind to their next
    /// values.
    pub(super) fn on_edge(&mut self, inp: &Inputs, tilt: [f32; 2], now: u64) -> Option<Cmd> {
        let hover = self.hover;
        self.bracket.armed = false;
        self.bracket.quiet_until = now + EDGE_QUIET_MS;
        self.edges += 1;
        if self.edges > MAX_EDGES {
            self.phase = Phase::Stopped(Stop::NoTrim);
            return None;
        }
        let b = &mut self.bracket;
        if let (Some((t0, m0)), Some(m)) = (b.probe_from.take(), inp.motors) {
            if self.thrust - t0 > 0.02 {
                b.slope = Some(((m.max - m0) / (self.thrust - t0)).max(0.2));
            }
        }
        b.t_u = b.t_u.max(self.thrust);
        b.rebase(hover);
        // Without rate-loop data nothing says where the integrator is: wind
        // nothing and stop if it stays missing.
        if let Some(i) = inp.i {
            if let Some(stop) = self.bound(i, tilt) {
                self.phase = Phase::Stopped(stop);
                return None;
            }
        }
        self.thrust = if self.tilt_deg > HARD_DEG {
            HARD_FRAC * hover
        } else {
            self.bracket.t_b
        };
        self.phase = Phase::Wind { since: now };
        Some(self.level(self.thrust))
    }

    /// The commit's thrust: [`COMMIT_STEP`] of hover above the highest
    /// unloading thrust, less where the busiest motor would pass
    /// [`COMMIT_MOTOR`].
    pub(super) fn commit_thrust(&self, inp: &Inputs) -> f32 {
        let b = &self.bracket;
        let slope = b.slope.unwrap_or(MOTOR_SLOPE);
        let step_to = b.t_u + COMMIT_STEP * b.hover_ref(self.hover);
        let headroom = inp
            .motors
            .map(|m| self.thrust + (COMMIT_MOTOR - m.max) / slope);
        headroom.map_or(step_to, |h| h.min(step_to)).min(THRUST_MAX)
    }

    /// Less than [`COMMIT_MIN`] of hover between the highest unloading
    /// thrust and the commit's thrust `to`: the launch stops, saturated (no
    /// climb margin), with the busiest motor at the least thrust that would
    /// have lifted.
    pub(super) fn no_climb_margin(&mut self, inp: &Inputs, to: f32) -> bool {
        let least = self.bracket.t_u + COMMIT_MIN * self.bracket.hover_ref(self.hover);
        if to >= least {
            return false;
        }
        if let Some(m) = inp.motors {
            let slope = self.bracket.slope.unwrap_or(MOTOR_SLOPE);
            self.max_motor = self.max_motor.max(m.max + slope * (least - self.thrust));
        }
        self.phase = Phase::Stopped(Stop::Saturated);
        self.outcome = Some(self.outcome_now(inp, true));
        true
    }

    /// The commit: a thrust step off the skids, as far above the highest
    /// unloading thrust as the motors allow.
    pub(super) fn start_commit(&mut self, inp: &Inputs, now: u64) -> Option<Cmd> {
        let to = self.commit_thrust(inp);
        if self.no_climb_margin(inp, to) {
            return None;
        }
        self.phase = Phase::Commit {
            since: now,
            from: self.thrust,
            to,
        };
        Some(self.level(self.thrust))
    }

    /// A commit that tipped or did not lift: the thrust is cut and the
    /// bracket runs again (a tilt bounds the trim; no lift asks for more
    /// thrust), once. A motor held at the top through it is no climb margin.
    pub(super) fn commit_failed(&mut self, inp: &Inputs, tilt: [f32; 2], now: u64) -> Option<Cmd> {
        let hover = self.hover;
        self.thrust = HARD_FRAC * hover;
        if self
            .saturated_since
            .is_some_and(|s| now.saturating_sub(s) >= SATURATION_MS)
        {
            self.phase = Phase::Stopped(Stop::Saturated);
            self.outcome = Some(self.outcome_now(inp, true));
            return None;
        }
        if self.bracket.commits >= COMMIT_RETRIES {
            self.phase = Phase::Stopped(Stop::NoTrim);
            return None;
        }
        self.bracket.commits += 1;
        self.bracket.armed = false;
        self.bracket.quiet_until = now + EDGE_QUIET_MS;
        let tipped = tilt.iter().any(|t| t.abs() > EDGE_DEG);
        match inp.i {
            Some(i) if tipped => {
                if let Some(stop) = self.bound(i, tilt) {
                    self.phase = Phase::Stopped(stop);
                    return None;
                }
            }
            _ => self.bracket.t_u += BRACKET_MARGIN * self.bracket.hover_ref(hover),
        }
        let b = &mut self.bracket;
        b.rebase(hover);
        self.phase = Phase::Wind { since: now };
        Some(self.level(self.thrust))
    }
}
