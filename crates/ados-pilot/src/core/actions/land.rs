//! Land: what it does on each vehicle, and the landing a plane starts from
//! its mission.

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavResult, COMMAND_ACK_DATA};
use ados_protocol::pilot::{LandAction, Owner, VehicleClass};

use super::ActionRes;
use crate::core::Pilot;
use crate::flows::banner;

/// The FC answers a landing-sequence start within this long, or the plane
/// returns home.
const LAND_START_ANSWER_MS: u64 = 1500;

/// What Land does on `class`: only a plane whose mission has a landing
/// sequence (`sequence`) can land; any other plane returns and circles.
fn land_action_of(class: VehicleClass, sequence: bool) -> Option<LandAction> {
    match class {
        VehicleClass::Multirotor | VehicleClass::Vtol => Some(LandAction::Land),
        VehicleClass::Fixedwing if sequence => Some(LandAction::LandingSequence),
        VehicleClass::Fixedwing => Some(LandAction::ReturnCircle),
        VehicleClass::Surface => None,
    }
}

impl Pilot {
    /// What Land does on this vehicle now; `None` on one the pilot does not
    /// fly.
    pub(in crate::core) fn land_action(&self) -> Option<LandAction> {
        if self.fc.unflown().is_some() {
            return None;
        }
        land_action_of(self.fc.vehicle_class(), self.land_sequence)
    }

    /// Land here. Only a multirotor the pilot flies, over ground whose height
    /// it measures, descends on the pilot's setpoints; everything else is the
    /// FC's to land: an ArduPlane drops those setpoints, and without a
    /// position or a measured height the pilot cannot slow for the ground.
    pub(in crate::core) fn do_land(&mut self, now_ms: u64) -> ActionRes {
        if !self.fc.armed {
            return Err("disarmed".into());
        }
        let Some(action) = self.land_action() else {
            return Err("vehicle_class".into());
        };
        self.note_operator_took(now_ms);
        self.launcher.clear();
        self.end_supervision();
        self.revoke("land");
        match action {
            LandAction::LandingSequence => self.start_landing_sequence(now_ms),
            LandAction::ReturnCircle => self.return_and_circle(now_ms),
            LandAction::Land => {
                let fc_flies =
                    matches!(self.owner(), Owner::MissionFc | Owner::FcMode | Owner::Idle);
                if fc_flies
                    || self.fc.vehicle_class() == VehicleClass::Vtol
                    || self.pos(now_ms).is_none()
                    || self.fc.rangefinder_agl(now_ms).is_none()
                {
                    self.land_in_place(now_ms);
                } else {
                    self.brake_hold(None);
                    self.landing = true;
                    self.note_land_asked(now_ms);
                }
            }
        }
        Ok(())
    }

    /// The FC jumps to the mission's landing sequence and flies it in AUTO
    /// (ArduPlane's own answer to `DO_LAND_START`).
    fn start_landing_sequence(&mut self, now_ms: u64) {
        let m = self.tx().command(MavCmd::MAV_CMD_DO_LAND_START, [0.0; 7]);
        self.mav(m);
        self.own_mode = Some((self.family().auto(), now_ms));
        self.mission_paused = false;
        self.set_owner(Owner::MissionFc, "land");
        self.land_start_ms = Some(now_ms);
        tracing::info!(target: "ados_pilot", "pilot_landing_sequence");
    }

    /// A plane that cannot land returns home, circles there, and says so.
    fn return_and_circle(&mut self, now_ms: u64) {
        self.land_start_ms = None;
        self.set_mode(self.family().land(false), now_ms);
        self.set_owner(Owner::FcMode, "land");
        self.banner = Some(banner("pilot.banner.land_return_circle", &[], now_ms));
    }

    /// The FC's answer to the landing-sequence start.
    pub(in crate::core) fn land_start_ack(&mut self, ack: &COMMAND_ACK_DATA, now_ms: u64) {
        if ack.command != MavCmd::MAV_CMD_DO_LAND_START || self.land_start_ms.is_none() {
            return;
        }
        match ack.result {
            MavResult::MAV_RESULT_ACCEPTED => self.land_start_ms = None,
            MavResult::MAV_RESULT_IN_PROGRESS => {}
            _ => self.land_start_failed("refused", now_ms),
        }
    }

    /// Every tick: a start the FC never answered.
    pub(in crate::core) fn check_land_start(&mut self, now_ms: u64) {
        if self
            .land_start_ms
            .is_some_and(|t| now_ms.saturating_sub(t) >= LAND_START_ANSWER_MS)
        {
            self.land_start_failed("no_answer", now_ms);
        }
    }

    /// The landing never began: the plane returns, unless someone else took
    /// it meanwhile.
    fn land_start_failed(&mut self, why: &'static str, now_ms: u64) {
        self.land_start_ms = None;
        tracing::warn!(target: "ados_pilot", why, "pilot_landing_sequence_failed");
        if self.fc.armed && self.owner() == Owner::MissionFc {
            self.return_and_circle(now_ms);
        }
    }
}
