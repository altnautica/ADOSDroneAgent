//! One tick of the state machine.

use super::*;

impl Liftoff {
    /// One tick: the frame to send, `None` once stopped.
    pub fn step(&mut self, inp: &Inputs) -> Option<Cmd> {
        let now = inp.now_ms;
        let dt = (now.saturating_sub(self.last_ms) as f32 / 1000.0).clamp(0.0, 0.1);
        self.last_ms = now;
        if let Phase::Stopped(_) = self.phase {
            return None;
        }
        if self.position_lost(inp) {
            return self.without_position();
        }
        let Some(att) = inp.att else {
            self.stop(Stop::FcLink);
            return self.hold_or_none();
        };
        if self.start.is_none() {
            self.start = inp.local;
            self.yaw = att.yaw;
        }
        let (r0, p0) = self.rest.unwrap_or((att.roll, att.pitch));
        let tilt = [(att.roll - r0).to_degrees(), (att.pitch - p0).to_degrees()];
        self.tilt_deg = tilt[0].abs().max(tilt[1].abs());
        if let Some(a) = inp.agl {
            if self.agl_window.len() == AGL_WINDOW_MAX {
                self.agl_window.pop_front();
            }
            self.agl_window.push_back((now, a));
        }
        while self
            .agl_window
            .front()
            .is_some_and(|&(t, _)| now.saturating_sub(t) > AGL_WINDOW_MS)
        {
            self.agl_window.pop_front();
        }
        let ekf_rise = match (self.start, inp.local) {
            (Some(s), Some(l)) => s.d - l.d,
            _ => 0.0,
        };
        // The rangefinder decides once it has a rest height to rise from: its
        // median, or, for a fast lift the median would see late, its newest
        // reading risen together with the FC's climb rate (neither the
        // estimate's creep nor the rangefinder's noise alone is enough).
        let agl_rise = self.rest_agl.zip(self.agl_now()).map(|(r0, a)| a - r0);
        let rise = agl_rise.unwrap_or(ekf_rise);
        let climbing = inp.local.is_some_and(|l| l.vd < -LIFT_VZ_MPS);
        let lifted = match agl_rise {
            Some(r) => {
                r > LIFT_RISE_M
                    || (climbing
                        && inp
                            .agl
                            .zip(self.rest_agl)
                            .is_some_and(|(a, r0)| a - r0 > LIFT_RISE_M))
            }
            None => ekf_rise > LIFT_RISE_M || climbing,
        };
        if self.on_ground() {
            if let Some(m) = inp.motors {
                self.max_motor = self.max_motor.max(m.max);
            }
            let saturating = self.rest.is_some() && inp.motors.is_some_and(|m| m.max > SATURATION);
            self.saturated_since = saturating.then(|| self.saturated_since.unwrap_or(now));
            if let Some(stop) = self.ground_stop(lifted, now) {
                self.phase = Phase::Stopped(stop);
                if stop == Stop::Saturated {
                    self.outcome = Some(self.outcome_now(inp, true));
                }
                return None;
            }
        }
        let hover = self.hover;
        let level_yaw = self.yaw;
        let att_cmd = |roll, pitch, thrust| Cmd::Attitude {
            roll,
            pitch,
            yaw: level_yaw,
            thrust,
        };
        match self.phase {
            Phase::Spool { since, steady } => {
                let spinning = inp
                    .motors
                    .map(|m| m.min > SPOOL_MIN_FRAC && m.spread_us <= SPOOL_SPREAD_US);
                let done = match spinning {
                    Some(true) => {
                        let s = steady.unwrap_or(now);
                        self.phase = Phase::Spool {
                            since,
                            steady: Some(s),
                        };
                        now.saturating_sub(s) >= SPOOL_STEADY_MS
                    }
                    Some(false) => {
                        self.phase = Phase::Spool {
                            since,
                            steady: None,
                        };
                        false
                    }
                    None => now.saturating_sub(since) >= SPOOL_BLIND_MS,
                };
                if done {
                    self.rest = Some((att.roll, att.pitch));
                    self.rest_agl = self.agl_now();
                    self.phase = if self.loading.iter().any(|&l| l) {
                        Phase::Level { since: now }
                    } else {
                        Phase::Find
                    };
                } else if now.saturating_sub(since) > SPOOL_TIMEOUT_MS {
                    self.phase = Phase::Stopped(Stop::Spool);
                    return None;
                }
                Some(att_cmd(r0, p0, SPOOL_THRUST))
            }
            Phase::Level { since } => {
                self.thrust = (self.thrust + dt * hover).min(LOAD_FRAC * hover);
                if let Some(i) = inp.i {
                    for (ax, &iv) in i.iter().enumerate() {
                        // Loaded once the integrator reached its target.
                        if self.loading[ax] && (iv - self.target[ax]) * self.lean[ax] >= 0.0 {
                            self.loading[ax] = false;
                        }
                    }
                } else {
                    self.loading = [false; 2];
                }
                if !self.loading.iter().any(|&l| l) || now.saturating_sub(since) > LOAD_TIMEOUT_MS {
                    self.loading = [false; 2];
                    self.phase = Phase::Find;
                }
                let lean = LOAD_LEAN_DEG.to_radians();
                let roll = r0
                    + if self.loading[0] {
                        self.lean[0] * lean
                    } else {
                        0.0
                    };
                let pitch = p0
                    + if self.loading[1] {
                        self.lean[1] * lean
                    } else {
                        0.0
                    };
                Some(att_cmd(roll, pitch, self.thrust))
            }
            Phase::Find => {
                if lifted {
                    return self.lift_off(inp, rise, dt, now);
                }
                if self.edge_seen(tilt, now) {
                    if Self::rising(inp) {
                        return self.rising_commit(inp, now);
                    }
                    return self.on_edge(inp, tilt, now);
                }
                let fast = K_FAST * hover;
                let rate = if self.thrust < fast {
                    fast / FAST_S
                } else {
                    EDGE_RATE * hover
                };
                self.thrust = (self.thrust + dt * rate).min(THRUST_MAX);
                Some(att_cmd(r0, p0, self.thrust))
            }
            Phase::Wind { since } => {
                if self.edge_seen(tilt, now) {
                    return self.on_edge(inp, tilt, now);
                }
                if let Some(stop) = self.blind(inp, now) {
                    self.phase = Phase::Stopped(stop);
                    return None;
                }
                self.toward_bracket_thrust(dt);
                let mut lean = [0.0f32; 2];
                let mut wound = true;
                if let Some(i) = inp.i {
                    for (ax, l) in lean.iter_mut().enumerate() {
                        if let Some(g) = self.bracket.goal[ax] {
                            let di = g - i[ax];
                            if di.abs() > WIND_TOL {
                                wound = false;
                                let cap = self.bracket.lean_deg[ax].to_radians();
                                *l = (di / WIND_K).clamp(-cap, cap);
                            }
                        }
                    }
                } else {
                    wound = false;
                }
                if wound || now.saturating_sub(since) > WIND_TIMEOUT_MS {
                    self.phase = Phase::Settle { since: now };
                    lean = [0.0; 2];
                }
                Some(att_cmd(r0 + lean[0], p0 + lean[1], self.thrust))
            }
            Phase::Settle { since } => {
                if self.edge_seen(tilt, now) {
                    return self.on_edge(inp, tilt, now);
                }
                if let Some(stop) = self.blind(inp, now) {
                    self.phase = Phase::Stopped(stop);
                    return None;
                }
                self.toward_bracket_thrust(dt);
                let settled =
                    self.tilt_deg < SETTLED_FRAC * EDGE_DEG && now >= self.bracket.quiet_until;
                if now.saturating_sub(since) >= SETTLE_MS && settled {
                    if self.bracket.done() {
                        return self.start_commit(inp, now);
                    }
                    self.bracket.probe_from = inp.motors.map(|m| (self.thrust, m.max));
                    self.phase = Phase::Probe;
                }
                Some(att_cmd(r0, p0, self.thrust))
            }
            Phase::Probe => {
                if lifted {
                    // Light enough to leave the ground before a side
                    // unloaded: the trim is close, and the climb-out takes
                    // the commit's thrust.
                    let to = self.commit_thrust(inp);
                    if self.no_climb_margin(inp, to) {
                        return None;
                    }
                    self.thrust = self.thrust.max(to);
                    return self.lift_off(inp, rise, dt, now);
                }
                if self.edge_seen(tilt, now) {
                    if Self::rising(inp) {
                        return self.rising_commit(inp, now);
                    }
                    return self.on_edge(inp, tilt, now);
                }
                if let Some(stop) = self.blind(inp, now) {
                    self.phase = Phase::Stopped(stop);
                    return None;
                }
                self.thrust = (self.thrust + dt * EDGE_RATE * hover).min(THRUST_MAX);
                Some(att_cmd(r0, p0, self.thrust))
            }
            Phase::Commit { since, from, to } => {
                if lifted {
                    return self.lift_off(inp, rise, dt, now);
                }
                let k = (now.saturating_sub(since) as f32 / COMMIT_RAMP_MS as f32).min(1.0);
                self.thrust = from + (to - from) * k;
                let over =
                    self.tilt_deg > COMMIT_TILT_DEG || now.saturating_sub(since) > COMMIT_WAIT_MS;
                if over && inp.local.is_none() && inp.agl.is_none() {
                    // Nothing says whether it has left the ground: the thrust
                    // is never cut on an aircraft that may be flying.
                    return self.lift_off(inp, rise, dt, now);
                }
                if over {
                    return self.commit_failed(inp, tilt, now);
                }
                Some(att_cmd(r0, p0, self.thrust))
            }
            Phase::Climb { .. } | Phase::Hold { .. } => self.step_climb(inp, rise, dt),
            Phase::Lost => Some(Cmd::Land),
            Phase::Stopped(_) => None,
        }
    }

    /// No position for [`POSITION_LOST_MS`]. The commit is not judged: it may
    /// already be off the ground, and it ends on its own.
    fn position_lost(&mut self, inp: &Inputs) -> bool {
        let now = inp.now_ms;
        self.no_local_since = match inp.local {
            Some(_) => None,
            None => Some(self.no_local_since.unwrap_or(now)),
        };
        !matches!(self.phase, Phase::Commit { .. })
            && self
                .no_local_since
                .is_some_and(|t| now.saturating_sub(t) >= POSITION_LOST_MS)
    }

    /// What follows a lost position: motors off on the ground, the FC's
    /// landing off it.
    fn without_position(&mut self) -> Option<Cmd> {
        if self.on_ground() {
            self.stop(Stop::NoPosition);
            return None;
        }
        self.phase = Phase::Lost;
        Some(Cmd::Land)
    }

    /// The tilt, saturation and timeout guards on the ground. The commit
    /// checked its motor margin before it began and runs its own limit
    /// ([`COMMIT_WAIT_MS`]): a motor near the top while it leaves the
    /// ground does not stop it.
    pub(super) fn ground_stop(&self, lifted: bool, now: u64) -> Option<Stop> {
        if lifted {
            return None;
        }
        if self.rest.is_some() && self.tilt_deg > ABORT_DEG {
            return Some(Stop::Tipping);
        }
        let committing = matches!(self.phase, Phase::Commit { .. });
        if !committing
            && self
                .saturated_since
                .is_some_and(|s| now.saturating_sub(s) >= SATURATION_MS)
        {
            return Some(Stop::Saturated);
        }
        (now.saturating_sub(self.began_ms) > GROUND_TIMEOUT_MS).then_some(Stop::Timeout)
    }

    /// The level attitude target at `thrust`.
    pub(super) fn level(&self, thrust: f32) -> Cmd {
        let (roll, pitch) = self.rest.unwrap_or((0.0, 0.0));
        Cmd::Attitude {
            roll,
            pitch,
            yaw: self.yaw,
            thrust,
        }
    }

    /// Off the skids: the outcome is taken and the climb begins.
    pub(super) fn lift_off(&mut self, inp: &Inputs, rise: f32, dt: f32, now: u64) -> Option<Cmd> {
        self.lifted = true;
        self.outcome = Some(self.outcome_now(inp, false));
        self.phase = Phase::Climb { since: now };
        self.step_climb(inp, rise, dt)
    }
}
