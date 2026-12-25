//! What the FC says it is and what is left in its battery.

use ados_protocol::mavlink::ardupilotmega::MavVtolState;
use ados_protocol::pilot::VehicleClass;

use super::FcState;
use crate::fc_profile::Firmware;
use crate::modes::Family;

/// A battery level older than this is unknown: the FC sends one every second,
/// and a monitor that dropped out repeats nothing.
pub const BATTERY_FRESH_MS: u64 = 5000;

/// HEARTBEAT `type` of the vehicles that do not fly.
const GROUND_ROVER: u32 = 10;
const SURFACE_BOAT: u32 = 11;
const SUBMARINE: u32 = 12;

impl FcState {
    /// Vehicle class from HEARTBEAT type and `Q_ENABLE`.
    pub fn vehicle_class(&self) -> VehicleClass {
        match self.mav_type {
            1 => {
                if self.params.get("Q_ENABLE").copied().unwrap_or(0.0) > 0.5 {
                    VehicleClass::Vtol
                } else {
                    VehicleClass::Fixedwing
                }
            }
            GROUND_ROVER | SURFACE_BOAT | SUBMARINE => VehicleClass::Surface,
            19..=24 => VehicleClass::Vtol,
            _ => VehicleClass::Multirotor,
        }
    }

    /// The firmware family whose mode numbers the FC reads.
    pub fn family(&self) -> Family {
        match self.mav_type {
            SUBMARINE => Family::Sub,
            _ => Family::from_class(self.vehicle_class()),
        }
    }

    /// Why the pilot does not fly this vehicle, as a refusal code: another
    /// firmware reads its mode numbers as other modes, and a rover, boat or
    /// submarine reads its setpoints as another vehicle's.
    pub fn unflown(&self) -> Option<&'static str> {
        if self.vehicle_class() == VehicleClass::Surface {
            Some("vehicle_class")
        } else if self.firmware != Some(Firmware::Ardupilot) {
            Some("firmware_unsupported")
        } else {
            None
        }
    }

    /// True while a VTOL is in forward flight.
    pub fn vtol_forward(&self) -> bool {
        self.vehicle_class() == VehicleClass::Vtol
            && self.vtol_state == Some(MavVtolState::MAV_VTOL_STATE_FW)
    }

    pub fn vtol_transitioning(&self) -> bool {
        matches!(
            self.vtol_state,
            Some(
                MavVtolState::MAV_VTOL_STATE_TRANSITION_TO_FW
                    | MavVtolState::MAV_VTOL_STATE_TRANSITION_TO_MC
            )
        )
    }

    /// The battery level, %, while the FC reports one
    /// ([`BATTERY_FRESH_MS`]).
    pub fn battery(&self, now_ms: u64) -> Option<f32> {
        self.battery_pct
            .filter(|s| now_ms.saturating_sub(s.at_ms) < BATTERY_FRESH_MS)
            .map(|s| s.v)
    }
}
