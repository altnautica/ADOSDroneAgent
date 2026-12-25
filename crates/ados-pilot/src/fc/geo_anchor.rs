//! Where the FC's local frame lies on the earth: one place in both, from
//! GLOBAL_POSITION_INT and the local position it was heard beside. The frame
//! stays put while the vehicle flies, so a place another aircraft reports is
//! put into it from here, however late the vehicle's own next fix is.

use ados_protocol::mavlink::ardupilotmega::GLOBAL_POSITION_INT_DATA;

use super::{LocalPos, Stamped, FRESH_MS};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoAnchor {
    /// Degrees.
    pub lat: f64,
    pub lon: f64,
    /// Above mean sea level, m.
    pub alt_msl_m: f64,
    /// The same place in the local NED frame, m.
    pub ned: [f32; 3],
}

impl GeoAnchor {
    /// The place `g` names, heard at `now_ms` with the last local position
    /// `local`: carried forward to now on its velocity. `None` before the EKF
    /// has a position (all zero) or without a fresh local one.
    pub fn of(
        g: &GLOBAL_POSITION_INT_DATA,
        local: Option<Stamped<LocalPos>>,
        now_ms: u64,
    ) -> Option<Self> {
        if g.lat == 0 && g.lon == 0 {
            return None;
        }
        let l = local?;
        let age_ms = now_ms.saturating_sub(l.at_ms);
        if age_ms >= FRESH_MS {
            return None;
        }
        let (p, dt) = (l.v, age_ms as f32 / 1000.0);
        Some(Self {
            lat: f64::from(g.lat) / 1e7,
            lon: f64::from(g.lon) / 1e7,
            alt_msl_m: f64::from(g.alt) / 1e3,
            ned: [p.n + p.vn * dt, p.e + p.ve * dt, p.d + p.vd * dt],
        })
    }

    /// The local frame stepped by `d` (an EKF position reset): the place
    /// moves with the vehicle until the FC's next fix.
    pub fn shift(&mut self, d: [f32; 3]) {
        for (v, s) in self.ned.iter_mut().zip(d) {
            *v += s;
        }
    }
}
