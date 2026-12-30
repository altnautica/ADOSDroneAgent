//! ArduPilot flight-mode tables, keyed by the firmware the FC runs.
//!
//! An ArduPilot `custom_mode` number means a different mode on each firmware:
//! `6` is RTL on Copter, FBWB on Plane and FOLLOW on Rover. The mode name the
//! state snapshot reports (decode) and the `custom_mode` a `DO_SET_MODE` command
//! carries (encode) must therefore both come from the table for the firmware
//! that is actually connected. This module is the one copy of those tables: the
//! MAVLink router decodes with it and the control surface encodes with it, so
//! the two can never disagree.
//!
//! `HEARTBEAT.type` (MAV_TYPE) alone cannot name the firmware: ArduPlane
//! reports `Q_MAV_TYPE` for a QuadPlane, so a plane can arrive as a
//! QUADROTOR. The firmware is identified from the banner STATUSTEXT ArduPilot
//! sends at boot and on every `PARAM_REQUEST_LIST` ([`ArduPilotFirmware::from_banner`]);
//! until then only a MAV_TYPE that just one firmware reports is trusted
//! ([`ArduPilotFirmware::resolve`]).
//!
//! PX4 packs its mode into `custom_mode` differently and is keyed on
//! `HEARTBEAT.autopilot` ([`MAV_AUTOPILOT_PX4`]), not on MAV_TYPE.

use crate::pilot::VehicleClass;

/// `HEARTBEAT.autopilot` for ArduPilot (`MAV_AUTOPILOT_ARDUPILOTMEGA`).
pub const MAV_AUTOPILOT_ARDUPILOT: i64 = 3;

/// `HEARTBEAT.autopilot` for PX4 (`MAV_AUTOPILOT_PX4`). Any other autopilot
/// value is decoded and encoded through the ArduPilot tables below.
pub const MAV_AUTOPILOT_PX4: i64 = 12;

/// ArduCopter `custom_mode` -> mode name.
const COPTER_MODES: &[(u32, &str)] = &[
    (0, "STABILIZE"),
    (1, "ACRO"),
    (2, "ALT_HOLD"),
    (3, "AUTO"),
    (4, "GUIDED"),
    (5, "LOITER"),
    (6, "RTL"),
    (7, "CIRCLE"),
    (9, "LAND"),
    (11, "DRIFT"),
    (13, "SPORT"),
    (14, "FLIP"),
    (15, "AUTOTUNE"),
    (16, "POSHOLD"),
    (17, "BRAKE"),
    (18, "THROW"),
    (19, "AVOID_ADSB"),
    (20, "GUIDED_NOGPS"),
    (21, "SMART_RTL"),
    (22, "FLOWHOLD"),
    (23, "FOLLOW"),
    (24, "ZIGZAG"),
    (25, "SYSTEMID"),
    (26, "AUTOROTATE"),
    (27, "AUTO_RTL"),
];

/// ArduPlane (including QuadPlane) `custom_mode` -> mode name.
const PLANE_MODES: &[(u32, &str)] = &[
    (0, "MANUAL"),
    (1, "CIRCLE"),
    (2, "STABILIZE"),
    (3, "TRAINING"),
    (4, "ACRO"),
    (5, "FBWA"),
    (6, "FBWB"),
    (7, "CRUISE"),
    (8, "AUTOTUNE"),
    (10, "AUTO"),
    (11, "RTL"),
    (12, "LOITER"),
    (14, "AVOID_ADSB"),
    (15, "GUIDED"),
    (17, "QSTABILIZE"),
    (18, "QHOVER"),
    (19, "QLOITER"),
    (20, "QLAND"),
    (21, "QRTL"),
    (22, "QAUTOTUNE"),
    (23, "QACRO"),
    (24, "THERMAL"),
    (25, "LOITER_ALT_QLAND"),
];

/// ArduRover (ground and boat frames) `custom_mode` -> mode name.
const ROVER_MODES: &[(u32, &str)] = &[
    (0, "MANUAL"),
    (1, "ACRO"),
    (3, "STEERING"),
    (4, "HOLD"),
    (5, "LOITER"),
    (6, "FOLLOW"),
    (7, "SIMPLE"),
    (10, "AUTO"),
    (11, "RTL"),
    (12, "SMART_RTL"),
    (15, "GUIDED"),
];

/// ArduSub `custom_mode` -> mode name.
const SUB_MODES: &[(u32, &str)] = &[
    (0, "STABILIZE"),
    (1, "ACRO"),
    (2, "ALT_HOLD"),
    (3, "AUTO"),
    (4, "GUIDED"),
    (7, "CIRCLE"),
    (9, "SURFACE"),
    (16, "POSHOLD"),
    (19, "MANUAL"),
    (20, "MOTOR_DETECT"),
    (21, "SURFTRAK"),
];

/// The ArduPilot firmware a MAV_TYPE identifies, which selects the mode table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArduPilotFirmware {
    Copter,
    Plane,
    Rover,
    Sub,
}

impl ArduPilotFirmware {
    /// The firmware a `HEARTBEAT.type` (MAV_TYPE wire value) suggests, or
    /// `None` for a type with no mode table here (generic, airship, antenna
    /// tracker, ...). A multirotor type is only a suggestion: a
    /// QuadPlane reports one too. Encoders use [`Self::resolve`].
    pub fn from_mav_type(mav_type: i64) -> Option<Self> {
        match mav_type {
            // COAXIAL, HELICOPTER, QUADROTOR, HEXAROTOR, OCTOROTOR, TRICOPTER,
            // DODECAROTOR, DECAROTOR: the frames ArduCopter reports, and the
            // Q_MAV_TYPE values a QuadPlane may report.
            2 | 3 | 4 | 13 | 14 | 15 | 29 | 35 => Some(Self::Copter),
            // FIXED_WING and the VTOL types (tailsitter duo/quad, tiltrotor,
            // fixed-rotor, tailsitter, tiltwing): ArduPlane and QuadPlane.
            1 | 19..=24 => Some(Self::Plane),
            // GROUND_ROVER, SURFACE_BOAT.
            10 | 11 => Some(Self::Rover),
            // SUBMARINE.
            12 => Some(Self::Sub),
            _ => None,
        }
    }

    /// The firmware a banner STATUSTEXT names (`"ArduPlane V4.5.7 (…)"`), or
    /// `None` for any other text.
    pub fn from_banner(text: &str) -> Option<Self> {
        match text.split_whitespace().next()? {
            "ArduCopter" | "APM:Copter" => Some(Self::Copter),
            "ArduPlane" | "APM:Plane" => Some(Self::Plane),
            "ArduRover" | "APM:Rover" => Some(Self::Rover),
            "ArduSub" | "APM:Sub" => Some(Self::Sub),
            _ => None,
        }
    }

    /// The mode table to use for a vehicle: the identified firmware when the
    /// banner has been seen; otherwise the firmware a MAV_TYPE only it reports
    /// names. A multirotor MAV_TYPE with no banner is `None`, because it may be
    /// a QuadPlane, where the copter RTL number commands FBWB.
    pub fn resolve(identified: Option<Self>, mav_type: i64) -> Option<Self> {
        identified.or(match Self::from_mav_type(mav_type) {
            Some(Self::Copter) => None,
            other => other,
        })
    }

    /// The snapshot's name for this firmware.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copter => "copter",
            Self::Plane => "plane",
            Self::Rover => "rover",
            Self::Sub => "sub",
        }
    }

    /// The firmware a snapshot name ([`Self::as_str`]) denotes.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "copter" => Some(Self::Copter),
            "plane" => Some(Self::Plane),
            "rover" => Some(Self::Rover),
            "sub" => Some(Self::Sub),
            _ => None,
        }
    }

    /// The `custom_mode` -> name table for this firmware.
    pub fn modes(self) -> &'static [(u32, &'static str)] {
        match self {
            Self::Copter => COPTER_MODES,
            Self::Plane => PLANE_MODES,
            Self::Rover => ROVER_MODES,
            Self::Sub => SUB_MODES,
        }
    }

    /// The name of `custom_mode` on this firmware, `None` when unmapped.
    pub fn mode_name(self, custom_mode: u32) -> Option<&'static str> {
        self.modes()
            .iter()
            .find(|(num, _)| *num == custom_mode)
            .map(|(_, name)| *name)
    }

    /// The `custom_mode` for an upper-case mode name on this firmware, `None`
    /// when the firmware has no such mode.
    pub fn custom_mode(self, name: &str) -> Option<u32> {
        self.modes()
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(num, _)| *num)
    }
}

/// How long the flight controller has to show a commanded mode that carries a
/// [`ModeOrder::fallback`] before the fallback is commanded instead.
pub const MODE_CONFIRM_MS: u64 = 1000;

/// An ArduPilot mode to command, and the one to command when the vehicle has
/// not entered it within [`MODE_CONFIRM_MS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeOrder {
    pub mode: u32,
    pub fallback: Option<u32>,
}

impl ModeOrder {
    const fn only(mode: u32) -> Self {
        Self {
            mode,
            fallback: None,
        }
    }
}

/// The return home of an ArduPilot vehicle. A multirotor flies SMART_RTL back
/// along its flown path, never the straight line of an RTL through whatever
/// it flew around, and lands in place when it has no path to retrace. A plane,
/// a QuadPlane and a rover run RTL.
pub const fn return_mode(class: VehicleClass) -> ModeOrder {
    match class {
        VehicleClass::Multirotor => ModeOrder {
            mode: 21,
            fallback: Some(9),
        },
        VehicleClass::Fixedwing | VehicleClass::Vtol | VehicleClass::Surface => ModeOrder::only(11),
    }
}

/// The position hold of an ArduPilot vehicle: LOITER on Copter and Plane,
/// QLOITER on a QuadPlane, HOLD on Rover.
pub const fn hold_mode(class: VehicleClass) -> ModeOrder {
    ModeOrder::only(match class {
        VehicleClass::Multirotor => 5,
        VehicleClass::Fixedwing => 12,
        VehicleClass::Vtol => 19,
        VehicleClass::Surface => 4,
    })
}

/// The landing of an ArduPilot vehicle: LAND on Copter, QLAND on a QuadPlane.
/// A plane cannot land without a runway approach, so it returns; a rover is
/// down already, so it holds.
pub const fn land_mode(class: VehicleClass) -> ModeOrder {
    match class {
        VehicleClass::Multirotor => ModeOrder::only(9),
        VehicleClass::Fixedwing => return_mode(class),
        VehicleClass::Vtol => ModeOrder::only(20),
        VehicleClass::Surface => hold_mode(class),
    }
}

/// The mode the companion computer flies the vehicle in: GUIDED.
pub const fn guided_mode(class: VehicleClass) -> u32 {
    match class {
        VehicleClass::Multirotor => 4,
        VehicleClass::Fixedwing | VehicleClass::Vtol | VehicleClass::Surface => 15,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [ArduPilotFirmware; 4] = [
        ArduPilotFirmware::Copter,
        ArduPilotFirmware::Plane,
        ArduPilotFirmware::Rover,
        ArduPilotFirmware::Sub,
    ];

    #[test]
    fn mav_type_selects_the_firmware_table() {
        for t in [2, 3, 4, 13, 14, 15, 29, 35] {
            assert_eq!(
                ArduPilotFirmware::from_mav_type(t),
                Some(ArduPilotFirmware::Copter),
                "{t}"
            );
        }
        for t in [1, 19, 20, 21, 22, 23, 24] {
            assert_eq!(
                ArduPilotFirmware::from_mav_type(t),
                Some(ArduPilotFirmware::Plane),
                "{t}"
            );
        }
        for t in [10, 11] {
            assert_eq!(
                ArduPilotFirmware::from_mav_type(t),
                Some(ArduPilotFirmware::Rover),
                "{t}"
            );
        }
        assert_eq!(
            ArduPilotFirmware::from_mav_type(12),
            Some(ArduPilotFirmware::Sub)
        );
        // GENERIC, ANTENNA_TRACKER, AIRSHIP, VTOL_RESERVED5.
        for t in [0, 5, 7, 25, -1] {
            assert_eq!(ArduPilotFirmware::from_mav_type(t), None, "{t}");
        }
    }

    #[test]
    fn rtl_differs_by_firmware() {
        assert_eq!(ArduPilotFirmware::Copter.custom_mode("RTL"), Some(6));
        assert_eq!(ArduPilotFirmware::Plane.custom_mode("RTL"), Some(11));
        assert_eq!(ArduPilotFirmware::Rover.custom_mode("RTL"), Some(11));
        // The copter RTL number is a manual mode elsewhere.
        assert_eq!(ArduPilotFirmware::Plane.mode_name(6), Some("FBWB"));
        assert_eq!(ArduPilotFirmware::Rover.mode_name(6), Some("FOLLOW"));
    }

    #[test]
    fn every_table_is_a_bijection() {
        for fw in ALL {
            for (num, name) in fw.modes() {
                assert_eq!(fw.custom_mode(name), Some(*num), "{fw:?} {name}");
                assert_eq!(fw.mode_name(*num), Some(*name), "{fw:?} {num}");
            }
        }
    }

    #[test]
    fn a_quadplane_reporting_a_multirotor_type_is_never_given_the_copter_table() {
        // Q_MAV_TYPE=QUADROTOR: the heartbeat says 2. Without the banner the
        // firmware is unknown, so no mode number is guessed.
        assert_eq!(ArduPilotFirmware::resolve(None, 2), None);
        let plane = ArduPilotFirmware::from_banner("ArduPlane V4.5.7 (4a6ff3b2)");
        assert_eq!(plane, Some(ArduPilotFirmware::Plane));
        let fw = ArduPilotFirmware::resolve(plane, 2).unwrap();
        assert_eq!(fw.custom_mode("RTL"), Some(11), "never the copter 6 (FBWB)");
        // A copter is a copter once its banner says so.
        let copter = ArduPilotFirmware::from_banner("ArduCopter V4.6.0 (1234abcd)");
        assert_eq!(
            ArduPilotFirmware::resolve(copter, 2),
            Some(ArduPilotFirmware::Copter)
        );
        // A type only one firmware reports needs no banner.
        assert_eq!(
            ArduPilotFirmware::resolve(None, 1),
            Some(ArduPilotFirmware::Plane)
        );
        assert_eq!(
            ArduPilotFirmware::resolve(None, 10),
            Some(ArduPilotFirmware::Rover)
        );
        // Other text names nothing.
        assert_eq!(ArduPilotFirmware::from_banner("ChibiOS: 1a2b3c"), None);
        assert_eq!(ArduPilotFirmware::from_banner(""), None);
        for fw in ALL {
            assert_eq!(ArduPilotFirmware::from_name(fw.as_str()), Some(fw));
        }
    }

    /// Each class's safe modes by the name its own firmware gives them.
    #[test]
    fn safe_modes_name_the_right_mode_on_each_class() {
        use VehicleClass::{Fixedwing, Multirotor, Surface, Vtol};
        let (copter, plane) = (ArduPilotFirmware::Copter, ArduPilotFirmware::Plane);
        let rover = ArduPilotFirmware::Rover;
        for (class, fw, order, mode, fallback) in [
            (
                Multirotor,
                copter,
                return_mode as fn(_) -> _,
                "SMART_RTL",
                Some("LAND"),
            ),
            (Fixedwing, plane, return_mode, "RTL", None),
            (Vtol, plane, return_mode, "RTL", None),
            (Multirotor, copter, hold_mode, "LOITER", None),
            (Fixedwing, plane, hold_mode, "LOITER", None),
            (Vtol, plane, hold_mode, "QLOITER", None),
            (Multirotor, copter, land_mode, "LAND", None),
            (Fixedwing, plane, land_mode, "RTL", None),
            (Vtol, plane, land_mode, "QLAND", None),
            (Surface, rover, return_mode, "RTL", None),
            (Surface, rover, hold_mode, "HOLD", None),
            (Surface, rover, land_mode, "HOLD", None),
        ] {
            let o: ModeOrder = order(class);
            assert_eq!(fw.mode_name(o.mode), Some(mode), "{class:?}");
            assert_eq!(
                o.fallback.and_then(|m| fw.mode_name(m)),
                fallback,
                "{class:?}"
            );
            assert_eq!(
                fw.mode_name(guided_mode(class)),
                Some("GUIDED"),
                "{class:?}"
            );
        }
    }
}
