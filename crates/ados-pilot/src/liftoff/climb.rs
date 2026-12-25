//! The climb: level off the skids, then the position target up to the launch
//! height.

use super::*;

impl Liftoff {
    /// Off the skids: level, then the position target.
    pub(super) fn step_climb(&mut self, inp: &Inputs, rise: f32, dt: f32) -> Option<Cmd> {
        if let Phase::Climb { since } = self.phase {
            let clear = rise > HANDOVER_RISE_M
                || inp.now_ms.saturating_sub(since) > CLIMB_MAX_MS
                || self.tilt_deg > CLIMB_TILT_DEG;
            match (clear, inp.local) {
                (true, Some(l)) => {
                    // Start the position target where the airframe is and
                    // moving as it moves, so the controller has no step.
                    self.phase = Phase::Hold {
                        ne: [l.n, l.e],
                        zt: l.d,
                        vne: [l.vn, l.ve],
                        vz: (-l.vd).clamp(0.0, CLIMB_MPS),
                    };
                }
                _ => {
                    // The lift-off thrust holds until the hand-over; with no
                    // climb rate to see, only the weight is carried.
                    let thrust = match inp.local {
                        Some(_) => self.thrust,
                        None => self.thrust.min(self.hover),
                    };
                    return Some(Cmd::Attitude {
                        roll: 0.0,
                        pitch: 0.0,
                        yaw: self.yaw,
                        thrust,
                    });
                }
            }
        }
        self.hold_or_none()
            .map(|c| self.climb_target(c, inp.motors, dt))
    }

    /// The position target once handed over: its drift eases to rest at
    /// [`DRIFT_DECEL_MPS2`]; its climb speeds up from the hand-over's climb
    /// rate to [`CLIMB_MPS`] (or slows, while a motor is near the top of its
    /// range), slowing into the launch height.
    pub(super) fn climb_target(&mut self, c: Cmd, motors: Option<Motors>, dt: f32) -> Cmd {
        let Phase::Hold { ne, zt, vne, vz } = self.phase else {
            return c;
        };
        let vz = if motors.is_some_and(|m| m.max > CLIMB_SATURATION) {
            (vz - dt * CLIMB_ACCEL_MPS2).max(CLIMB_MIN_MPS.min(vz))
        } else {
            (vz + dt * CLIMB_ACCEL_MPS2).min(CLIMB_MPS)
        };
        let goal = self.start.map_or(0.0, |s| s.d) - self.alt_m;
        let left = (zt - goal).max(0.0);
        let v = vz.min((2.0 * CLIMB_DECEL_MPS2 * left).sqrt());
        let zt = (zt - v * dt).max(goal);
        let speed = vne[0].hypot(vne[1]);
        let vne = if speed > 0.0 {
            let k = (speed - dt * DRIFT_DECEL_MPS2).max(0.0) / speed;
            [vne[0] * k, vne[1] * k]
        } else {
            [0.0; 2]
        };
        let ne = [ne[0] + vne[0] * dt, ne[1] + vne[1] * dt];
        self.phase = Phase::Hold { ne, zt, vne, vz };
        Cmd::Position {
            pos: [ne[0], ne[1], zt],
            vel: [vne[0], vne[1], if zt > goal { -v } else { 0.0 }],
            yaw: self.yaw,
        }
    }

    pub(super) fn hold_or_none(&self) -> Option<Cmd> {
        match self.phase {
            Phase::Hold { ne, zt, .. } => Some(Cmd::Position {
                pos: [ne[0], ne[1], zt],
                vel: [0.0; 3],
                yaw: self.yaw,
            }),
            _ => None,
        }
    }
}
