//! A `vantage` skill goal: plan toward the point that sees the lost
//! subject's predicted area, and tell the lease holder how it goes.

use ados_protocol::pilot::{AvoidMode, AvoidState, Goal, GoalStatus, VantageState};

use crate::core::{Out, Pilot};
use crate::geo::{self, V2};
use crate::planner::{self, Ask};
use crate::vantage::VantageChoice;

/// A vantage goal has arrived within this of its point...
const VANTAGE_ARRIVE_M: f32 = 1.0;
/// ...and below this ground speed.
const VANTAGE_STILL_MPS: f32 = 0.3;
/// `hold_reason` while a vantage goal finds no point that sees the
/// predicted area.
pub const HOLD_NO_VANTAGE: &str = "no-vantage";

impl Pilot {
    /// The planner's job for a vantage goal. `None` when there is none to
    /// make: the vehicle holds, and the holder is told.
    pub(super) fn vantage_ask(&mut self, goal: &Goal, pos: V2, now_ms: u64) -> Option<Ask> {
        self.plans.forget();
        let lease_id = self.auth.lease().map(|l| l.id)?;
        let Some(spec) = &goal.vantage else {
            self.plan = planner::Plan::hold(AvoidState::Clear);
            self.out.push(Out::GoalStatus(GoalStatus::new(
                lease_id,
                VantageState::NoVantage,
                0.0,
            )));
            return None;
        };
        // No fresh scan, for any reason (never seen, stale, avoidance off):
        // the obstacle map does not show what hides the subject, and an
        // empty map would claim a full view from anywhere. The vehicle holds
        // and the holder hears no vantage, with no coverage.
        if !self.obstacles.scan_fresh(now_ms) {
            let state = match self.obstacle_data_state(now_ms) {
                Some(s) => s,
                None if self.settings.pilot.avoid == AvoidMode::Off => AvoidState::Off,
                None => AvoidState::Stale,
            };
            self.plan = planner::Plan::hold(state);
            self.out.push(Out::GoalStatus(GoalStatus::new(
                lease_id,
                VantageState::NoVantage,
                0.0,
            )));
            return None;
        }
        Some(Ask::Vantage {
            spec: Box::new(spec.clone()),
            from: pos,
            fence: (self.fc.home_ne(), self.settings.pilot.max_dist()),
            margin: self.margin(),
            max_speed: goal.max_speed_mps.min(self.limits_now(now_ms).v_h).max(0.5),
        })
    }

    /// Tell the lease holder about the point chosen.
    pub(super) fn report_vantage(&mut self, c: &VantageChoice, now_ms: u64) {
        let (Some(lease_id), Some(pos)) = (self.auth.lease().map(|l| l.id), self.pos_ne(now_ms))
        else {
            return;
        };
        let mut status = GoalStatus::new(lease_id, VantageState::NoVantage, c.coverage);
        status.occluder_ne = c.occluder.map(|o| o.ne);
        status.occluder_width_m = c.occluder.map(|o| o.width_m);
        if let Some(p) = c.point {
            let speed = self
                .fc
                .fresh_local(now_ms)
                .map_or(f32::INFINITY, |l| l.vn.hypot(l.ve));
            status.vantage_ne = Some(p);
            status.state = if geo::dist(pos, p) < VANTAGE_ARRIVE_M && speed < VANTAGE_STILL_MPS {
                VantageState::Arrived
            } else {
                VantageState::Enroute
            };
        }
        self.out.push(Out::GoalStatus(status));
    }
}
