//! The flight controller's side of a supervised lift-off, shared by the
//! pilot's launch (`core/actions/liftoff.rs`) and the setup wizard's hop
//! (`setup/flight/liftoff.rs`): the FC setup before arming ([`Prep`]), the
//! rate-loop and motor streams, the motor outputs in the lift-off's terms
//! ([`motors`]) and ground contact after a stop ([`Liftoff::ground_contact`]).

use super::{Inputs, Liftoff, Motors, GCS_PID_ROLL_PITCH, GUID_OPTIONS_THRUST};
use crate::fc::rates::Rates;

/// The FC setup is re-sent this often until the FC reports it…
const RESEND_MS: u64 = 1000;
/// …and the launch fails without it after this long.
const TIMEOUT_MS: u64 = 6000;
/// The rate-loop and motor streams the lift-off reads: PID_TUNING and
/// SERVO_OUTPUT_RAW, at [`STREAM_HZ`].
const STREAMS: [u32; 2] = [194, 36];
const STREAM_HZ: f32 = 25.0;
/// Rate-loop, motor and attitude data older than this is not used.
pub const FRESH_MS: u64 = 500;
/// A stopped lift-off holds thrust at zero this long before the disarm.
pub const SPINDOWN_MS: u64 = 300;
/// The FC's heartbeat shows the disarm within a second; a frame that got
/// lost is sent again after this long.
pub const DISARM_RESEND_MS: u64 = 1500;
/// A supervised take-off fails after this long: the lift-off's own ground
/// limit plus the climb to the launch height.
pub const TAKEOFF_TIMEOUT_MS: u64 = 120_000;
/// Ground contact: no higher than at rest by more than this (m), and not
/// climbing faster than this (m/s).
const GROUND_RISE_M: f32 = 0.05;
const GROUND_VZ_MPS: f32 = 0.2;

/// One frame the FC setup sends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PrepCmd {
    ParamSet(&'static str, f32),
    ParamRequest(&'static str),
    /// `MAV_CMD_SET_MESSAGE_INTERVAL` for a message id, at a rate in Hz.
    MessageInterval(u32, f32),
}

/// Where the FC setup stands.
#[derive(Debug, Clone, PartialEq)]
pub enum Prepared {
    /// The FC reports both bits and its `MOT_THST_HOVER`.
    Ready,
    /// Not yet: send these (empty between re-sends).
    Pending(Vec<PrepCmd>),
}

/// Before arming, the FC reads SET_ATTITUDE_TARGET thrust as thrust
/// (`GUID_OPTIONS` bit 3), streams its roll and pitch rate loop
/// (`GCS_PID_MASK`), and reports its `MOT_THST_HOVER`. The bits are ORed into
/// the FC's own values.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Prep {
    /// When the setup began, and when it was last sent.
    since: Option<u64>,
    sent: u64,
}

impl Prep {
    /// One tick at `now_ms` against the FC's parameters as read so far.
    /// `Err` with the launch's error code once the FC has not reported the
    /// setup for [`TIMEOUT_MS`].
    pub fn step(
        &mut self,
        now_ms: u64,
        params: impl Fn(&str) -> Option<f32>,
    ) -> Result<Prepared, &'static str> {
        let has = |n: &str, bits: u32| params(n).is_some_and(|v| (v as u32) & bits == bits);
        let hover_known = params("MOT_THST_HOVER").is_some();
        if has("GUID_OPTIONS", GUID_OPTIONS_THRUST)
            && has("GCS_PID_MASK", GCS_PID_ROLL_PITCH)
            && hover_known
        {
            return Ok(Prepared::Ready);
        }
        let since = *self.since.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) > TIMEOUT_MS {
            return Err("liftoff_fc_params");
        }
        if self.sent != 0 && now_ms.saturating_sub(self.sent) < RESEND_MS {
            return Ok(Prepared::Pending(Vec::new()));
        }
        self.sent = now_ms.max(1);
        let mut out = Vec::with_capacity(5);
        for (name, bits) in [
            ("GUID_OPTIONS", GUID_OPTIONS_THRUST),
            ("GCS_PID_MASK", GCS_PID_ROLL_PITCH),
        ] {
            out.push(match params(name) {
                Some(v) => PrepCmd::ParamSet(name, ((v as u32) | bits) as f32),
                None => PrepCmd::ParamRequest(name),
            });
        }
        if !hover_known {
            out.push(PrepCmd::ParamRequest("MOT_THST_HOVER"));
        }
        out.extend(streams());
        Ok(Prepared::Pending(out))
    }
}

/// The rate-loop and motor stream requests, sent with the setup and again
/// as the lift-off begins.
pub fn streams() -> [PrepCmd; 2] {
    STREAMS.map(|id| PrepCmd::MessageInterval(id, STREAM_HZ))
}

/// The motor outputs fresh at `now_ms`, as shares of the FC's PWM range,
/// for the frame `FRAME_CLASS` names; `None` without fresh outputs.
pub fn motors(rates: &Rates, params: impl Fn(&str) -> Option<f32>, now_ms: u64) -> Option<Motors> {
    let n = match params("FRAME_CLASS").map(|v| v as u32) {
        Some(2 | 5) => 6,
        Some(3 | 4 | 12 | 14) => 8,
        Some(7) => 3,
        _ => 4,
    };
    let pwm = |k: &str, d: f32| params(k).filter(|v| *v > 0.0).unwrap_or(d);
    let (lo, hi) = (pwm("MOT_PWM_MIN", 1000.0), pwm("MOT_PWM_MAX", 2000.0));
    rates
        .fresh_motors(n, now_ms, FRESH_MS)
        .filter(|o| !o.is_empty() && hi > lo)
        .map(|o| {
            let max = *o.iter().max().unwrap_or(&0);
            let min = *o.iter().min().unwrap_or(&0);
            let frac = |v: u16| ((f32::from(v) - lo) / (hi - lo)).clamp(0.0, 1.0);
            Motors {
                max: frac(max),
                min: frac(min),
                spread_us: max - min,
            }
        })
}

impl Liftoff {
    /// Ground contact after a stop, from the pilot's own evidence (the FC's
    /// landed state clears as soon as the thrust passes half of hover, skids
    /// still down): never lifted, no higher than at rest, not climbing, and
    /// a downward rangefinder (when fitted) reading no more than at rest.
    pub fn ground_contact(&self, inp: &Inputs) -> bool {
        let (Some(rest), Some(now)) = (self.start(), inp.local) else {
            return false;
        };
        let range_ok = match (self.rest_agl(), inp.agl) {
            (Some(r0), Some(r)) => r - r0 <= GROUND_RISE_M,
            _ => true,
        };
        !self.lifted_ever()
            && rest.d - now.d <= GROUND_RISE_M
            && now.vd.abs() <= GROUND_VZ_MPS
            && range_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn params<'a>(m: &'a HashMap<&'static str, f32>) -> impl Fn(&str) -> Option<f32> + 'a {
        |n| m.get(n).copied()
    }

    #[test]
    fn the_setup_is_sent_paced_until_the_fc_reports_it() {
        let mut fc = HashMap::from([("GUID_OPTIONS", 1.0)]);
        let mut prep = Prep::default();
        let Ok(Prepared::Pending(first)) = prep.step(100, params(&fc)) else {
            panic!("pending");
        };
        assert_eq!(
            first,
            [
                PrepCmd::ParamSet("GUID_OPTIONS", (1 | GUID_OPTIONS_THRUST) as f32),
                PrepCmd::ParamRequest("GCS_PID_MASK"),
                PrepCmd::ParamRequest("MOT_THST_HOVER"),
                PrepCmd::MessageInterval(194, 25.0),
                PrepCmd::MessageInterval(36, 25.0),
            ]
        );
        assert_eq!(
            prep.step(100 + RESEND_MS - 1, params(&fc)),
            Ok(Prepared::Pending(Vec::new())),
            "not re-sent before the pace"
        );
        assert!(
            matches!(prep.step(100 + RESEND_MS, params(&fc)), Ok(Prepared::Pending(c)) if c.len() == 5)
        );
        fc.insert("GUID_OPTIONS", (1 | GUID_OPTIONS_THRUST) as f32);
        fc.insert("GCS_PID_MASK", GCS_PID_ROLL_PITCH as f32);
        fc.insert("MOT_THST_HOVER", 0.35);
        assert_eq!(prep.step(2_000, params(&fc)), Ok(Prepared::Ready));
    }

    #[test]
    fn the_setup_fails_when_the_fc_never_reports_it() {
        let fc = HashMap::new();
        let mut prep = Prep::default();
        assert!(prep.step(0, params(&fc)).is_ok());
        assert!(prep.step(TIMEOUT_MS, params(&fc)).is_ok());
        assert_eq!(
            prep.step(TIMEOUT_MS + 1, params(&fc)),
            Err("liftoff_fc_params")
        );
    }
}
