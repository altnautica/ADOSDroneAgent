//! ArduPilot custom-mode numbers the pilot commands and classifies.

use ados_protocol::flight_modes::{self, ArduPilotFirmware};
use ados_protocol::pilot::VehicleClass;

/// Copter modes.
pub mod copter {
    pub const ALT_HOLD: u32 = 2;
    pub const AUTO: u32 = 3;
    pub const GUIDED: u32 = 4;
    pub const LOITER: u32 = 5;
    pub const RTL: u32 = 6;
    pub const LAND: u32 = 9;
    pub const AUTOTUNE: u32 = 15;
    pub const POSHOLD: u32 = 16;
    pub const BRAKE: u32 = 17;
    pub const SMART_RTL: u32 = 21;
    pub const AUTO_RTL: u32 = 27;
}

/// Plane (and QuadPlane) modes.
pub mod plane {
    pub const CIRCLE: u32 = 1;
    pub const FBWA: u32 = 5;
    pub const CRUISE: u32 = 7;
    pub const AUTOTUNE: u32 = 8;
    pub const AUTO: u32 = 10;
    pub const RTL: u32 = 11;
    pub const LOITER: u32 = 12;
    pub const TAKEOFF: u32 = 13;
    pub const GUIDED: u32 = 15;
    pub const QHOVER: u32 = 18;
    pub const QLOITER: u32 = 19;
    pub const QLAND: u32 = 20;
    pub const QRTL: u32 = 21;
    pub const QAUTOTUNE: u32 = 22;
}

/// Rover (and boat) modes.
pub mod rover {
    pub const AUTO: u32 = 10;
    pub const RTL: u32 = 11;
    pub const SMART_RTL: u32 = 12;
}

/// Submarine modes.
pub mod sub {
    pub const AUTO: u32 = 3;
    pub const GUIDED: u32 = 4;
}

/// The firmware family on the FC, from the HEARTBEAT. The pilot flies the
/// first two; a rover (or boat) and a submarine it only reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Copter,
    Plane,
    Rover,
    Sub,
}

impl Family {
    /// Family from the vehicle class (fixed-wing and VTOL types fly
    /// ArduPlane). A submarine shares its class with the rovers:
    /// [`crate::fc::FcState::family`] tells it apart.
    pub fn from_class(class: VehicleClass) -> Self {
        match class {
            VehicleClass::Multirotor => Self::Copter,
            VehicleClass::Fixedwing | VehicleClass::Vtol => Self::Plane,
            VehicleClass::Surface => Self::Rover,
        }
    }

    /// The vehicle class whose modes this family flies.
    fn class(self, vtol: bool) -> VehicleClass {
        match self {
            Self::Copter => VehicleClass::Multirotor,
            Self::Plane if vtol => VehicleClass::Vtol,
            Self::Plane => VehicleClass::Fixedwing,
            Self::Rover | Self::Sub => VehicleClass::Surface,
        }
    }

    pub fn guided(self) -> u32 {
        match self {
            Self::Sub => sub::GUIDED,
            _ => flight_modes::guided_mode(self.class(false)),
        }
    }

    pub fn auto(self) -> u32 {
        match self {
            Self::Copter => copter::AUTO,
            Self::Plane => plane::AUTO,
            Self::Rover => rover::AUTO,
            Self::Sub => sub::AUTO,
        }
    }

    pub fn land(self, vtol: bool) -> u32 {
        flight_modes::land_mode(self.class(vtol)).mode
    }

    pub fn is_auto(self, mode: u32) -> bool {
        match self {
            Self::Copter => mode == copter::AUTO || mode == copter::AUTO_RTL,
            _ => mode == self.auto(),
        }
    }

    pub fn is_autotune(self, mode: u32) -> bool {
        match self {
            Self::Copter => mode == copter::AUTOTUNE,
            Self::Plane => mode == plane::AUTOTUNE || mode == plane::QAUTOTUNE,
            Self::Rover | Self::Sub => false,
        }
    }

    pub fn is_rtl(self, mode: u32) -> bool {
        match self {
            Self::Copter => matches!(mode, copter::RTL | copter::SMART_RTL),
            Self::Plane => matches!(mode, plane::RTL | plane::QRTL),
            Self::Rover => matches!(mode, rover::RTL | rover::SMART_RTL),
            Self::Sub => false,
        }
    }

    pub fn is_land(self, mode: u32) -> bool {
        match self {
            Self::Copter => mode == copter::LAND,
            Self::Plane => mode == plane::QLAND,
            Self::Rover | Self::Sub => false,
        }
    }

    /// A mode an FC failsafe action can select: a return or a landing, and
    /// on Copter also AUTO_RTL ("Auto DO_LAND_START or RTL") and BRAKE
    /// ("Brake or Land"). Entered with no operator command, it is the FC's
    /// failsafe (or an RC switch) that the pilot never overrides.
    pub fn is_failsafe_mode(self, mode: u32) -> bool {
        self.is_rtl(mode)
            || self.is_land(mode)
            || (self == Self::Copter && matches!(mode, copter::AUTO_RTL | copter::BRAKE))
    }

    /// The hold mode `hand_to_fc` selects: a VTOL's is its hover hold, never
    /// the plane LOITER that would fly it forward.
    pub fn hand_mode(self, name: &str, vtol: bool) -> u32 {
        match (self, name) {
            (Self::Copter, "poshold") => copter::POSHOLD,
            (Self::Copter, "althold") => copter::ALT_HOLD,
            _ => flight_modes::hold_mode(self.class(vtol)).mode,
        }
    }

    /// Display name of a custom mode.
    pub fn mode_name(self, mode: u32) -> String {
        let fw = match self {
            Self::Copter => Some(ArduPilotFirmware::Copter),
            Self::Plane => Some(ArduPilotFirmware::Plane),
            Self::Rover => Some(ArduPilotFirmware::Rover),
            Self::Sub => None,
        };
        fw.and_then(|f| f.mode_name(mode))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("MODE {mode}"))
    }
}
