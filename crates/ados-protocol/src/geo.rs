//! The one earth model the agent turns WGS84 fixes into local metres with.
//!
//! [`LocalTangent`] is the flat-earth equirectangular projection ArduPilot
//! itself uses (`AP_Common/Location.cpp`'s `LOCATION_SCALING_FACTOR`), with
//! the same earth radius, so a local offset computed here and one the flight
//! controller computes from the same fixes agree to well under the GPS noise
//! floor. That matters wherever the result meets the FC's local NED frame: a
//! goto target, a redirected reposition, a beacon fix fused against the
//! vehicle's local position, a swarm setpoint. Within a few kilometres of the
//! origin the projection error is far below a GNSS fix's own; it is not valid
//! for hundreds of kilometres and is not used that way.

use std::f64::consts::PI;

/// Earth radius ArduPilot's location maths uses (`AP_Common/Location.h`).
/// Matching it exactly is deliberate: the FC and the agent must not disagree
/// about how far apart two fixes are.
pub const EARTH_RADIUS_M: f64 = 6_378_100.0;

/// Metres per degree of latitude under [`EARTH_RADIUS_M`]. 111 318.845…, which
/// is `LOCATION_SCALING_FACTOR * 1e7`.
pub const DEG_TO_M: f64 = EARTH_RADIUS_M * PI / 180.0;

/// Degrees per metre of latitude: the inverse of [`DEG_TO_M`].
pub const M_TO_DEG: f64 = 1.0 / DEG_TO_M;

/// A local north-east-down frame tangent to the earth at one geodetic origin.
///
/// Caches `cos(lat)` of the origin, so projecting many fixes about one origin
/// costs no trigonometry per fix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTangent {
    /// Origin latitude, degrees.
    pub lat_deg: f64,
    /// Origin longitude, degrees.
    pub lon_deg: f64,
    /// Origin altitude, metres.
    pub alt_m: f64,
    cos_lat: f64,
}

impl LocalTangent {
    /// A frame at the given geodetic origin.
    pub fn new(lat_deg: f64, lon_deg: f64, alt_m: f64) -> Self {
        Self {
            lat_deg,
            lon_deg,
            alt_m,
            cos_lat: lat_deg.to_radians().cos(),
        }
    }

    /// A geodetic fix as `[north, east, down]` metres from the origin. Down
    /// is positive down, so a fix above the origin has a negative `down`.
    /// Across the antimeridian is the short way round.
    pub fn to_ned(&self, lat_deg: f64, lon_deg: f64, alt_m: f64) -> [f64; 3] {
        [
            (lat_deg - self.lat_deg) * DEG_TO_M,
            wrap_180(lon_deg - self.lon_deg) * DEG_TO_M * self.cos_lat,
            -(alt_m - self.alt_m),
        ]
    }

    /// Inverse of [`Self::to_ned`]: `(lat_deg, lon_deg, alt_m)`, longitude in
    /// `[-180, 180]`.
    ///
    /// A pole-adjacent origin (`cos(lat) -> 0`) leaves longitude at the
    /// origin's rather than dividing by about zero: a NaN or absurd target
    /// radiated at the FC is a crash.
    pub fn to_geo(&self, ned: [f64; 3]) -> (f64, f64, f64) {
        let lat = self.lat_deg + ned[0] * M_TO_DEG;
        let lon = if self.cos_lat.abs() < 1e-9 {
            self.lon_deg
        } else {
            wrap_180(self.lon_deg + ned[1] * M_TO_DEG / self.cos_lat)
        };
        (lat, lon, self.alt_m - ned[2])
    }

    /// Horizontal distance from the origin to a fix, metres.
    pub fn distance_m(&self, lat_deg: f64, lon_deg: f64) -> f64 {
        let [n, e, _] = self.to_ned(lat_deg, lon_deg, self.alt_m);
        n.hypot(e)
    }
}

/// A longitude or longitude difference brought into `[-180, 180]`. A value
/// already in range is returned unchanged (no rounding from a modulo).
fn wrap_180(deg: f64) -> f64 {
    if deg > 180.0 {
        deg - 360.0
    } else if deg < -180.0 {
        deg + 360.0
    } else {
        deg
    }
}

/// Degrees to the MAVLink `1e7` fixed-point integer form, saturating instead of
/// wrapping. A wrapped latitude is a setpoint on the other side of the planet.
pub fn deg_to_e7(deg: f64) -> i32 {
    if !deg.is_finite() {
        return 0;
    }
    (deg * 1e7).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

/// MAVLink `1e7` fixed-point degrees back to degrees.
pub fn e7_to_deg(e7: i32) -> f64 {
    e7 as f64 / 1e7
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIRKENES: (f64, f64, f64) = (69.7269, 30.0453, 120.0);
    const BENGALURU: (f64, f64, f64) = (12.9716, 77.5946, 920.0);

    #[test]
    fn one_degree_of_latitude_is_the_standard_arc() {
        let p = LocalTangent::new(0.0, 0.0, 0.0).to_ned(1.0, 0.0, 0.0);
        // 111.3 km, the textbook figure for one degree of latitude.
        assert!((p[0] - 111_318.845).abs() < 0.01, "north {}", p[0]);
        assert_eq!(p[1], 0.0);
    }

    #[test]
    fn east_scales_with_the_cosine_of_latitude() {
        let equator = LocalTangent::new(0.0, 0.0, 0.0).to_ned(0.0, 1.0, 0.0);
        let north = LocalTangent::new(KIRKENES.0, KIRKENES.1, 0.0).to_ned(
            KIRKENES.0,
            KIRKENES.1 + 1.0,
            0.0,
        );
        assert!((equator[1] - 111_318.845).abs() < 0.01);
        let expect = 111_318.845 * KIRKENES.0.to_radians().cos();
        assert!((north[1] - expect).abs() < 0.01, "east {}", north[1]);
    }

    #[test]
    fn down_is_positive_down() {
        let o = LocalTangent::new(BENGALURU.0, BENGALURU.1, BENGALURU.2);
        let up = o.to_ned(BENGALURU.0, BENGALURU.1, BENGALURU.2 + 10.0);
        assert!((up[2] + 10.0).abs() < 1e-9, "d {}", up[2]);
    }

    #[test]
    fn geodetic_round_trip_is_exact_at_local_scale() {
        for origin in [KIRKENES, BENGALURU, (-33.8688, 151.2093, 40.0)] {
            let o = LocalTangent::new(origin.0, origin.1, origin.2);
            for ned in [
                [0.0, 0.0, 0.0],
                [8.0, -8.0, 2.5],
                [-120.0, 240.0, -35.0],
                [500.0, 500.0, 0.0],
            ] {
                let (lat, lon, alt) = o.to_geo(ned);
                let back = o.to_ned(lat, lon, alt);
                let err = (0..3).map(|i| (back[i] - ned[i]).abs()).fold(0.0, f64::max);
                assert!(err < 1e-6, "origin {origin:?} offset {ned:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn the_antimeridian_is_a_short_hop() {
        let o = LocalTangent::new(0.0, 179.9999, 0.0);
        let p = o.to_ned(0.0, -179.9999, 0.0);
        assert!((p[1] - 22.26).abs() < 0.01, "east {}", p[1]);
        let (_, lon, _) = o.to_geo([0.0, 22.263_769, 0.0]);
        assert!((lon + 179.9999).abs() < 1e-9, "lon {lon}");
        assert!((o.distance_m(0.0, -179.9999) - 22.26).abs() < 0.01);
    }

    #[test]
    fn pole_origin_does_not_emit_a_nan_longitude() {
        let (lat, lon, alt) = LocalTangent::new(90.0, 0.0, 100.0).to_geo([10.0, 10.0, 0.0]);
        assert!(lat.is_finite() && lon.is_finite() && alt.is_finite());
        assert_eq!(lon, 0.0, "longitude is pinned rather than divided by ~0");
    }

    #[test]
    fn e7_conversion_saturates_instead_of_wrapping() {
        assert_eq!(deg_to_e7(12.9716), 129_716_000);
        assert!((e7_to_deg(129_716_000) - 12.9716).abs() < 1e-9);
        assert_eq!(deg_to_e7(f64::NAN), 0);
        assert_eq!(deg_to_e7(1e9), i32::MAX);
        assert_eq!(deg_to_e7(-1e9), i32::MIN);
    }

    /// `ados-swarm` keeps its own copy of this projection so it stays a
    /// one-dependency crate; the two must not drift apart.
    #[test]
    fn the_swarm_projection_is_this_one() {
        assert_eq!(ados_swarm::geo::EARTH_RADIUS_M, EARTH_RADIUS_M);
        for origin in [KIRKENES, BENGALURU, (-33.8688, 151.2093, 40.0)] {
            let ours = LocalTangent::new(origin.0, origin.1, origin.2);
            let swarm = ados_swarm::GeoOrigin::new(origin.0, origin.1, origin.2);
            let fix = (origin.0 + 0.0013, origin.1 - 0.0021, origin.2 + 7.5);
            let a = ours.to_ned(fix.0, fix.1, fix.2);
            let b = swarm.to_ned(fix.0, fix.1, fix.2);
            assert_eq!(a, [b.n, b.e, b.d]);
            let back = ados_swarm::geo::Ned::new(a[0], a[1], a[2]);
            assert_eq!(ours.to_geo(a), swarm.to_geo(back));
        }
    }
}
