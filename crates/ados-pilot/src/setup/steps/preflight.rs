//! `preflight`: the `air` wizard's preconditions. A completed `ground`
//! wizard, every pilot readiness item green, the operator's open-area
//! confirmation and a battery at 80 % or more.

use serde_json::{json, Map, Value};

use crate::setup::fcstate::Class;
use crate::setup::schema::{obj, Action, ActionStyle, Confirm};
use crate::setup::step::{step_core, ActErr, Cx, Step, StepCore};
use crate::setup::takeoff_gate::{open_area_m, AreaClear};

pub const MIN_BATTERY_PCT: i8 = 80;

#[derive(Default)]
pub struct Preflight {
    core: StepCore,
}

pub fn blockers(cx: &Cx) -> Vec<String> {
    let mut b = Vec::new();
    if !cx.ground_done {
        b.push("setup.blocker.ground_not_done".to_string());
    }
    if cx.fc.armed {
        b.push("setup.blocker.armed".to_string());
    }
    match cx.fc.battery(cx.now) {
        None => b.push("setup.blocker.battery_unknown".to_string()),
        Some(p) if p < MIN_BATTERY_PCT => b.push("setup.blocker.battery_low".to_string()),
        Some(_) => {}
    }
    if cx.params.putting_back() {
        b.push("setup.blocker.params_put_back".to_string());
    }
    for r in &cx.inputs.readiness_blockers {
        b.push(r.clone());
    }
    b
}

impl Step for Preflight {
    step_core!("preflight");

    fn begin(&mut self, cx: &mut Cx) {
        self.core = StepCore::default();
        let radius = open_area_m(cx.adapter.class);
        self.core.args.insert("open_area_m".into(), json!(radius));
        // Interpolated by the body ("nothing within {radius} m") and the battery blocker ("below {pct} %").
        self.core.args.insert("radius".into(), json!(radius));
        self.core.args.insert("pct".into(), json!(MIN_BATTERY_PCT));
        self.core.body_variant = (cx.adapter.class != Class::Multirotor).then_some("plane");
        self.refresh(cx);
    }

    fn tick(&mut self, cx: &mut Cx) {
        if !self.core.state.is_terminal() {
            self.refresh(cx);
        }
    }

    fn action(&mut self, id: &str, _args: &Map<String, Value>, cx: &mut Cx) -> Result<(), ActErr> {
        if id != "confirm_area" {
            return Err("unknown_action");
        }
        let b = blockers(cx);
        if !b.is_empty() {
            return Err("blocked");
        }
        let radius_m = open_area_m(cx.adapter.class);
        cx.data.area = Some(AreaClear {
            radius_m,
            at: cx.fc.latlon,
        });
        self.core.done(obj([
            ("battery_pct", json!(cx.fc.battery(cx.now))),
            ("open_area_m", json!(radius_m)),
        ]));
        Ok(())
    }
}

impl Preflight {
    fn refresh(&mut self, cx: &Cx) {
        self.core.blockers = blockers(cx);
        match cx.fc.battery(cx.now) {
            Some(p) => self.core.set_live("battery_pct", p),
            None => {
                self.core.live.remove("battery_pct");
            }
        }
        let confirm = Action::new("confirm_area", ActionStyle::Primary, Confirm::Hold);
        self.core.wait_user(if self.core.blockers.is_empty() {
            vec![confirm]
        } else {
            Vec::new()
        });
    }
}
