//! What must hold before any motor of a wizard flight starts: the aircraft's
//! temporary values are back, the pilot reports it ready, the battery can fly
//! the step, and the operator confirmed the open area here for this class.
//!
//! Every arm asks this again ([`super::flight::Hop`]), and every action that
//! leads to one ([`super::step::Step::takes_off`]): a wizard resumed the next
//! morning, a step retried, and the second take-off of a tune are the same
//! take-off to whoever stands next to the aircraft.

use super::fcstate::Class;
use super::step::{Cx, Step};

/// The least charge a take-off after the first needs, % (the first needs
/// [`super::steps::preflight::MIN_BATTERY_PCT`]).
pub const MIN_TAKEOFF_PCT: i8 = 50;
/// The area was confirmed for this place: further away it is another one, m.
const AREA_MOVED_M: f32 = 30.0;
/// Metres per degree of latitude.
const M_PER_DEG: f32 = 111_319.5;

/// The radius the operator confirms clear, m. A plane, and a VTOL that flies
/// as one, uses the whole of its tuning box
/// ([`super::adapters::Adapter::tuning_box_m`]).
pub fn open_area_m(class: Class) -> u32 {
    match class {
        Class::Multirotor => 30,
        Class::Fixedwing | Class::Vtol => 400,
    }
}

/// The operator's confirmation: how far it is clear, and round where.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AreaClear {
    pub radius_m: u32,
    /// `(lat, lon)` in degE7, `None` without a position.
    pub at: Option<(i32, i32)>,
}

impl AreaClear {
    /// It covers a flight of `radius_m` from `here`.
    fn covers(&self, radius_m: u32, here: Option<(i32, i32)>) -> bool {
        self.radius_m >= radius_m
            && self
                .at
                .zip(here)
                .is_none_or(|(a, b)| apart_m(a, b) <= AREA_MOVED_M)
    }
}

/// The distance between two `(lat, lon)` in degE7, m (flat earth: they are
/// one field apart).
fn apart_m(a: (i32, i32), b: (i32, i32)) -> f32 {
    let deg = |x: i32, y: i32| (i64::from(x) - i64::from(y)) as f32 / 1e7;
    let north = deg(a.0, b.0) * M_PER_DEG;
    let east = deg(a.1, b.1) * M_PER_DEG * (a.0 as f32 / 1e7).to_radians().cos();
    north.hypot(east)
}

/// The operator confirmed the open area this class needs, round the point
/// the run flies about: its first take-off, or here before that.
pub fn area_clear(cx: &Cx) -> bool {
    let about = cx.data.box_latlon.or(cx.fc.latlon);
    cx.data
        .area
        .is_some_and(|a| a.covers(open_area_m(cx.adapter.class), about))
}

/// What the texts of [`refusal`]'s codes name, for a step that flies.
pub(super) fn blocker_args(step: &mut dyn Step, class: Class) {
    if step.flight() {
        let args = &mut step.core_mut().args;
        args.insert("pct".into(), MIN_TAKEOFF_PCT.into());
        args.insert("radius".into(), open_area_m(class).into());
    }
}

/// Why no motor may start now, as the code of its `setup.blocker` text.
pub fn refusal(cx: &Cx) -> Option<&'static str> {
    if cx.params.putting_back() {
        Some("params_put_back")
    } else if !cx.inputs.readiness_blockers.is_empty() {
        Some("readiness")
    } else {
        match cx.fc.battery(cx.now) {
            None => Some("battery_unknown"),
            Some(p) if p < MIN_TAKEOFF_PCT => Some("battery_low"),
            Some(_) if !area_clear(cx) => Some("open_area"),
            Some(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmation_covers_its_own_field_and_radius() {
        let home = (129_716_000, 775_946_000);
        let here = AreaClear {
            radius_m: 30,
            at: Some(home),
        };
        assert!(here.covers(30, Some(home)));
        // 20 m and 50 m north.
        assert!(here.covers(30, Some((home.0 + 1797, home.1))));
        assert!(!here.covers(30, Some((home.0 + 4492, home.1))));
        // A plane needs more than a hover's circle.
        assert!(!here.covers(400, Some(home)));
        // Indoors nothing tells the places apart.
        assert!(here.covers(30, None));
    }

    #[test]
    fn a_vtol_flies_a_planes_circle() {
        assert_eq!(open_area_m(Class::Vtol), open_area_m(Class::Fixedwing));
        for class in [Class::Fixedwing, Class::Vtol] {
            let a =
                crate::setup::adapters::Adapter::new(crate::setup::fcstate::Fw::ArduPilot, class);
            assert!(open_area_m(class) as f32 >= a.tuning_box_m(true));
        }
    }
}
