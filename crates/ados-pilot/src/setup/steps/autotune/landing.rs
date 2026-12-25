//! The throttle stick that lands a tune: the FC saves the gains on the disarm
//! in its tune mode, so the aircraft comes down on the stick, not in LAND.

use super::*;

/// Descent above [`SLOW_BELOW_M`], and below it down to the ground, m/s.
const DESCENT_MPS: f32 = 1.0;
const TOUCHDOWN_MPS: f32 = 0.4;
const SLOW_BELOW_M: f32 = 2.0;
/// The FC's full-stick descent when it reports none of its limits, m/s.
const DEFAULT_DN_MPS: f32 = 2.5;
/// ArduCopter's `THR_DZ` default, thousandths of the stick's travel.
const DEFAULT_DZ: f32 = 100.0;

/// The descent to ask for at `height` m over the ground. An unknown height
/// is a low one.
pub(super) fn descent_mps(height: Option<f32>) -> f32 {
    if height.is_some_and(|h| h > SLOW_BELOW_M) {
        DESCENT_MPS
    } else {
        TOUCHDOWN_MPS
    }
}

/// The stick (0 bottom, 0.5 centre) that descends at `want` on an FC whose
/// full stick descends at `dn`, with `dead` of the travel either side of the
/// centre doing nothing.
pub(super) fn throttle_for(want: f32, dn: f32, dead: f32) -> f32 {
    ((0.5 - dead) * (1.0 - want / dn)).clamp(0.0, 0.5)
}

/// The landing's throttle stick now.
pub(super) fn throttle(cx: &Cx) -> f32 {
    let want = descent_mps(cx.fc.rangefinder_agl(cx.now).or_else(|| height(cx)));
    let vtol = cx.adapter.class == Class::Vtol;
    // The descent limit is 0 where it follows the climb limit; the older
    // names are in cm/s.
    let names: &[(&str, f32)] = if vtol {
        &[("Q_PILOT_SPD_DN", 1.0), ("Q_PILOT_SPD_UP", 1.0)]
    } else {
        &[
            ("PILOT_SPD_DN", 1.0),
            ("PILOT_SPEED_DN", 100.0),
            ("PILOT_SPD_UP", 1.0),
            ("PILOT_SPEED_UP", 100.0),
        ]
    };
    let dn = names
        .iter()
        .find_map(|&(n, per)| cx.params.get(n).map(|v| v / per).filter(|v| *v > 0.0))
        .unwrap_or(DEFAULT_DN_MPS);
    let dead = if vtol {
        0.0
    } else {
        cx.params.get("THR_DZ").unwrap_or(DEFAULT_DZ) / 1000.0
    };
    throttle_for(want, dn, dead)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FC's side of the stick: ArduCopter's descent for a stick position.
    fn fc_descent(z: f32, dn: f32, dead: f32) -> f32 {
        let bottom = 0.5 - dead;
        if z >= bottom {
            0.0
        } else {
            dn * (bottom - z) / bottom
        }
    }

    #[test]
    fn the_stick_descends_at_one_metre_a_second_and_slows_near_the_ground() {
        assert_eq!(descent_mps(Some(8.0)), 1.0);
        assert_eq!(descent_mps(Some(2.1)), 1.0);
        assert_eq!(descent_mps(Some(2.0)), 0.4);
        assert_eq!(descent_mps(None), 0.4);
        for (dn, dead) in [(2.5, 0.1), (1.5, 0.1), (5.0, 0.2), (2.5, 0.0)] {
            for want in [0.4, 1.0] {
                let got = fc_descent(throttle_for(want, dn, dead), dn, dead);
                assert!((got - want).abs() < 1e-3, "{got} for {want} at {dn}/{dead}");
            }
        }
        // An FC that cannot descend that fast gets all it can do.
        assert_eq!(throttle_for(1.0, 0.8, 0.1), 0.0);
    }
}
