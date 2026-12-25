//! The pilot's own holds and its landing while no operator stick session owns
//! the vehicle: a pause, a lease revoked, a link-loss hold, stale obstacle
//! data, an unverified position, a goto's arrival and the pilot's landing.
//! They fly the hold model ([`crate::model::Multirotor`]) on the profile
//! limits ([`crate::model::Limits`]); only the operator's sticks fly the
//! stick limits ([`super::sticks`]).

use ados_protocol::pilot::{AvoidState, ControlMode, Owner, VehicleClass};

use super::limiter::{Limited, Motion, NeAsk};
use super::{progress, HOLD_OBSTACLE_CLOSE, HOLD_OBSTACLE_STALE, LAND_SWITCH_AGL_M, STOPPED_MPS};
use crate::core::position_check::HOLD_POSITION_UNVERIFIED;
use crate::core::Pilot;
use crate::geo::{self, V2};
use crate::model::{Command, StickIn};

impl Pilot {
    pub(super) fn fly_hold(
        &mut self,
        axes: [f32; 4],
        pos: [f32; 3],
        yaw: f32,
        dt: f32,
        now_ms: u64,
    ) {
        let mut lim = self.hold_limits(axes, now_ms);
        // An unverified position: a hold is a zero-velocity brake, never a
        // position hold on the estimate.
        let unverified = self.position_unverified(now_ms).is_some();
        if unverified {
            use crate::core::position_check::UNVERIFIED_MAX_MPS;
            lim.v_h = lim.v_h.min(UNVERIFIED_MAX_MPS);
            self.mr.shaper.v = geo::clamp_len(self.mr.shaper.v, lim.v_h);
        }
        let mut axes = self.axes_on_data(axes, now_ms);
        if self.landing {
            axes[2] = -1.0;
            if self.land_hands_over(now_ms) {
                return;
            }
        }
        self.floor_lands(axes[2], now_ms);
        let b = self.vertical_bounds(lim.v_up, lim.v_down, None, false, now_ms);
        let person = self.landing_held(&b, now_ms);
        let turn = self.guard_turn([pos[0], pos[1]], yaw, now_ms);
        if turn.is_some() {
            self.mr.hold_yaw = turn;
        }
        let vel = self
            .fc
            .fresh_local(now_ms)
            .map_or([0.0; 3], |l| [l.vn, l.ve, l.vd]);
        let inp = StickIn {
            axes,
            pos,
            vel,
            yaw,
            dt,
        };
        let mut out: Option<Limited> = None;
        let mut mr = std::mem::take(&mut self.mr);
        let limit = |v: V2| {
            let ask = NeAsk {
                v,
                v_cap: lim.v_h,
                subject: None,
                a_up: lim.a_h,
                dt,
            };
            out.insert(self.limit_ne(&ask, now_ms)).v
        };
        let cmd = mr.step(&inp, &lim, limit, b.vd());
        self.mr = mr;
        // Judged against what is asked, not the shaped velocity: the shaper
        // follows what flew, push included, so it may point back.
        let ask = if axes[0] == 0.0 && axes[1] == 0.0 {
            [0.0, 0.0]
        } else {
            crate::model::Multirotor::stick_velocity(axes, yaw, &lim)
        };
        self.judge_owner(ask, out, now_ms);
        let close = out.is_some_and(|o| o.close);
        self.passing_hold(self.owner_hold(close, person, now_ms));
        let m = match cmd {
            Command::Hold { .. } if unverified => {
                self.fc_hold = None;
                // A tripped flow check measured the EKF's velocity off by
                // the flow's (an external position that stopped pins it
                // while the vehicle flies on), so zero on it is not zero
                // over the ground: ask minus that gap while it is tripped.
                let v = self
                    .flow_brake_ne(now_ms)
                    .map_or([0.0; 3], |v| [v[0], v[1], 0.0]);
                Motion::Velocity { v, yaw_rate: 0.0 }
            }
            Command::Hold { pos, yaw } => {
                self.setpoint = Some(pos);
                // Outside `ados` no operator steers this hold (the axes are
                // zeroed): the FC's GUIDED keeps the target once given, so it
                // is sent once, and a ground station's reposition is not
                // overwritten on the next tick.
                if self.control_mode() != ControlMode::Ados {
                    let same = self
                        .fc_hold
                        .is_some_and(|h| h.iter().zip(pos).all(|(a, b)| (a - b).abs() < 0.05));
                    if same && turn.is_none() {
                        return;
                    }
                    self.fc_hold = Some(pos);
                }
                Motion::Hold {
                    p: pos,
                    v: [0.0; 3],
                    yaw,
                }
            }
            Command::Velocity { vel, yaw_rate } => {
                self.fc_hold = None;
                Motion::Velocity { v: vel, yaw_rate }
            }
        };
        self.send(m, now_ms);
        if let Some(o) = out {
            // A hold walked out of a margin sends no velocity: the push still
            // builds from what the limiter answered.
            self.sent_ne = Some((o.v, now_ms));
        }
    }

    /// `axes` as far as the obstacle data lets them fly: with unknown
    /// obstacles nothing is asked. Scans that arrive empty where a surface
    /// should be leave the vertical stick live: climbing or descending out
    /// of the scan plane is how that resolves, and the planar lidar never
    /// braked it.
    pub(super) fn axes_on_data(&self, axes: [f32; 4], now_ms: u64) -> [f32; 4] {
        if !self.obstacle_data_stale(now_ms) {
            axes
        } else if self.stale_on_empty_scans(now_ms) {
            [0.0, 0.0, axes[2], 0.0]
        } else {
            [0.0; 4]
        }
    }

    /// The pilot's landing reached the height the FC's own land mode takes
    /// over at, or lost the height it descends on: the FC lands from here.
    pub(super) fn land_hands_over(&mut self, now_ms: u64) -> bool {
        if self.height_unknown(now_ms) {
            self.land_in_place(now_ms);
            return true;
        }
        if self.agl(now_ms).is_none_or(|a| a >= LAND_SWITCH_AGL_M) {
            return false;
        }
        let m = self
            .family()
            .land(self.fc.vehicle_class() == VehicleClass::Vtol);
        self.set_mode(m, now_ms);
        self.set_owner(Owner::FcMode, "land");
        self.land_handed_over();
        true
    }

    /// Landing protection: full down held at the floor lands.
    pub(super) fn floor_lands(&mut self, thr: f32, now_ms: u64) {
        let at_floor = self.agl(now_ms).is_some_and(|a| a < LAND_SWITCH_AGL_M);
        if self
            .land_protect
            .update(thr < -0.9 && at_floor, now_ms, 1500)
        {
            self.landing = true;
        }
    }

    /// The published avoid state of the sticks or a hold that asked `ask`.
    pub(super) fn judge_owner(&mut self, ask: V2, out: Option<Limited>, now_ms: u64) {
        self.brake_avoid = match out {
            _ if self.obstacle_data_stale(now_ms) => AvoidState::Stale,
            Some(o) if o.close || (o.cut && progress(ask, o.v) < STOPPED_MPS) => {
                AvoidState::Blocked
            }
            Some(o) if o.cut => AvoidState::Detour,
            _ if self.obstacle_data_unavailable(now_ms) => AvoidState::Unavailable,
            _ => AvoidState::Clear,
        };
    }

    /// Why the sticks or a hold wait, if they do: unknown obstacles, one
    /// inside the hard stop (`close`), a person under a landing (`person`),
    /// a position not trusted.
    pub(super) fn owner_hold(
        &self,
        close: bool,
        person: Option<&'static str>,
        now_ms: u64,
    ) -> Option<&'static str> {
        if self.obstacle_data_stale(now_ms) && !self.landing {
            Some(HOLD_OBSTACLE_STALE)
        } else if person.is_some() {
            person
        } else if close {
            Some(HOLD_OBSTACLE_CLOSE)
        } else if self.position_unverified(now_ms).is_some() {
            Some(HOLD_POSITION_UNVERIFIED)
        } else {
            None
        }
    }
}
