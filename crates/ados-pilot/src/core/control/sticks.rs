//! Stick flight: the operator's sticks fly the pilot's one shaped reference
//! ([`super::MotionRef`]) on the profile's stick limits.

use ados_protocol::pilot::ControlMode;

use super::limiter::{Motion, NeAsk};
use super::motion_ref::{leash_within, REF_LEASH_M, SHAPER_REPORT_MPS};
use super::{FC_POS_GAIN, FLOOR_AGL_M};
use crate::core::{limit, trace, Pilot};
use crate::geo;
use crate::model::StickAsk;

impl Pilot {
    /// The operator's sticks fly the pilot's one reference
    /// ([`super::MotionRef`]) on the stick limits: what they ask after the centre
    /// threshold and the expo is reached at the accelerate limit, and a
    /// released stick brakes to a hold at the brake limit, holding where the
    /// reference stops. The vertical speed and the yaw rate ramp and brake
    /// the same way on their own accelerations. Only a safety cut steps it:
    /// the limiter ([`super::limiter`]) or a speed cap coming on.
    pub(super) fn fly_sticks(
        &mut self,
        axes: [f32; 4],
        pos: [f32; 3],
        yaw: f32,
        dt: f32,
        now_ms: u64,
    ) {
        let mut lim = self.stick_limits(now_ms);
        // An unverified position: the sticks fly slowly, and a hold is a
        // velocity brake, never a position hold on the estimate.
        let unverified = self.position_unverified(now_ms).is_some();
        let capped = unverified || self.speed_capped(now_ms);
        let agl = self.agl(now_ms);
        let mut axes = self.axes_on_data(axes, now_ms);
        if self.landing {
            // The pilot's landing is no stick flight: it descends at the
            // profile's own descent speed, as every autonomous path flies.
            lim.v_down = self.limits_now(now_ms).v_down;
            axes[2] = -1.0;
            if self.land_hands_over(now_ms) {
                return;
            }
        }
        self.floor_lands(axes[2], now_ms);
        let b = self.vertical_bounds(lim.v_up, lim.v_down, None, false, now_ms);
        let vz = b.vd();
        let pos_ne = [pos[0], pos[1]];
        let ask = StickAsk::of(axes, yaw, &lim);
        let mut r = self.motion_ref(pos, yaw, now_ms);
        let mut limits = 0;
        // Horizontal. A speed cap that comes on mid-flight holds at once.
        if capped && geo::norm(r.sh.v) > lim.v_h + 1e-3 {
            r.sh.reset(geo::clamp_len(r.sh.v, lim.v_h));
            limits |= limit::NAV_CAP;
        }
        let shaped = r.sh.track(ask.ne, &lim.shape(), dt);
        if geo::dist(shaped, ask.ne) > SHAPER_REPORT_MPS {
            limits |= limit::SHAPER;
        }
        let out = self.limit_ne(
            &NeAsk {
                v: shaped,
                v_cap: lim.v_h,
                subject: None,
                a_up: lim.a_acc,
                dt,
            },
            now_ms,
        );
        let v = out.v;
        limits |= out.by;
        // The speed the sticks may fly now: the seen-space brake holds them
        // below the profile when the space the lidar has seen free is short.
        let v_cap = if out.by & limit::SEEN_SPACE != 0 {
            lim.v_h.min(geo::norm(v))
        } else {
            lim.v_h
        };
        if unverified || geo::norm(v) < geo::norm(shaped) - 1e-3 {
            // A cut that slows flies at once from the vehicle's own
            // position, and hands its velocity back to the reference:
            // leaving the obstacle is shaped again from what flew.
            r.cut(pos_ne, v);
        } else {
            if geo::dist(v, shaped) > 1e-3 {
                // The push back out of the margin (or a fence's slide)
                // moves the reference with it, so a hold walks out.
                r.sh.reset(v);
            }
            // The reference point moves on what flies, held near the vehicle
            // while it moves; standing still it is the hold point and stays,
            // wherever the vehicle drifts (or a ground station repositions
            // it outside `ados`). Capped, the FC's pull toward the reference
            // may add only what the cap leaves.
            if v != [0.0, 0.0] {
                let reach = if capped {
                    (lim.v_h - geo::norm(v)).clamp(0.0, REF_LEASH_M)
                } else {
                    REF_LEASH_M
                };
                r.p = leash_within(geo::add(r.p, geo::scale(v, dt)), pos_ne, reach);
            }
        }
        // Vertical (NED: down positive). A bound the reference is past cuts
        // it at once, and its height never lies beyond the vehicle's toward
        // a floor or a ceiling it is at. Faster than the profile's own speed
        // (a profile change, a skill's descent handed over), it brakes on
        // the vertical acceleration instead.
        if r.vert.v > vz.1 && vz.1 < lim.v_down {
            r.vert.reset(vz.1);
        } else if r.vert.v < vz.0 && vz.0 > -lim.v_up {
            r.vert.reset(vz.0);
        }
        let vd = if self.landing {
            // The landing's descent steps to its speed and its cap.
            let vd = ask.vd.clamp(vz.0, vz.1);
            r.vert.reset(vd);
            vd
        } else {
            r.vert
                .track(ask.vd.clamp(vz.0, vz.1), lim.a_v, lim.jerk_v, dt)
        };
        let mut d = r.d + vd * dt;
        if !self.landing && agl.is_some_and(|a| a < FLOOR_AGL_M) {
            d = d.min(pos[2]);
        }
        if agl.is_some_and(|a| a >= b.ceil) {
            d = d.max(pos[2]);
        }
        if vd != 0.0 {
            r.d = d.clamp(pos[2] - REF_LEASH_M, pos[2] + REF_LEASH_M);
        } else {
            r.d = d;
        }
        // Heading: the yaw rate ramps and brakes on the yaw acceleration,
        // and the heading holds where the turn stops.
        let yaw_cmd = r.slew_rate(ask.yaw_rate, lim.yaw_dps2.to_radians(), dt);
        // Unverified, or landing: the height is flown as velocity only, never
        // a reference leading the vehicle.
        if unverified || self.landing {
            r.d = pos[2];
        }
        // A goal taking over goes on from the velocity flown.
        r.ask = r.sh.v;
        r.at_ms = now_ms;
        self.motion_ref = Some(r);

        // Judged against what the sticks ask, not the shaped velocity: the
        // reference follows what flew, push included, so it may point back.
        self.judge_owner(ask.ne, Some(out), now_ms);
        let person = self.landing_held(&b, now_ms);
        let person = person.or(b.held.filter(|_| ask.vd > 0.0));
        let hold = self.owner_hold(out.close, person, now_ms);
        if hold.is_some() {
            limits |= limit::HOLD;
        }
        self.passing_hold(hold);
        self.stick = Some(trace::StickTick {
            at_ms: now_ms,
            ask,
            v,
            a: r.sh.a,
            vd,
            yaw_rate: r.yaw_rate,
            cmd: geo::add(v, geo::scale(geo::sub(r.p, pos_ne), FC_POS_GAIN)),
            braking: ask.is_release() && !r.at_rest(),
            input_age_ms: self
                .fs
                .timers
                .input_age_ms(now_ms)
                .map_or(0, |a| u32::try_from(a).unwrap_or(u32::MAX)),
            input_seq: self.sessions.last_seq().unwrap_or(0),
            limits,
            lim,
            v_cap,
        });

        if unverified {
            self.fc_hold = None;
            let v = [v[0], v[1], vd];
            let yaw_rate = r.yaw_rate;
            self.send(Motion::Velocity { v, yaw_rate }, now_ms);
            return;
        }
        let sp = [r.p[0], r.p[1], r.d];
        self.setpoint = Some(sp);
        // Outside `ados` no operator steers this hold (the axes are zeroed):
        // the FC's GUIDED keeps the target once given, so a reference at
        // rest is sent once, and a ground station's reposition is not
        // overwritten on the next tick.
        if self.control_mode() != ControlMode::Ados && r.at_rest() {
            let same = self
                .fc_hold
                .is_some_and(|h| h.iter().zip(sp).all(|(a, b)| (a - b).abs() < 0.05));
            if same {
                return;
            }
            self.fc_hold = Some(sp);
        } else {
            self.fc_hold = None;
        }
        self.send(
            Motion::Track {
                p: sp,
                v: [v[0], v[1], vd],
                a: [r.sh.a[0], r.sh.a[1], r.vert.a],
                yaw: yaw_cmd,
            },
            now_ms,
        );
    }
}
