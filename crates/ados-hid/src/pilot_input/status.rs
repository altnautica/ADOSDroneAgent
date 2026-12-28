//! The control mode in force on the ground station, and the emergency latch.

use ados_link_model::control_mode::{ControlMode, ModeSource};

/// The effective mode from the latest drone report and the emergency latch.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModeTracker {
    drone: Option<ControlMode>,
    emergency: bool,
}

impl ModeTracker {
    /// A drone report. The emergency latch clears once the drone echoes `elrs`.
    pub fn report(&mut self, mode: ControlMode) {
        self.drone = Some(mode);
        if mode == ControlMode::Elrs {
            self.emergency = false;
        }
    }

    /// The operator held the emergency combo.
    pub fn emergency(&mut self) {
        self.emergency = true;
    }

    /// The same with no drone report: the pad moved to another drone. The
    /// emergency latch stays, as the operator asked for the RC link whichever
    /// drone is flown.
    pub fn without_drone(self) -> Self {
        Self {
            drone: None,
            ..self
        }
    }

    pub fn effective(&self) -> (ControlMode, ModeSource) {
        if self.emergency {
            (ControlMode::Elrs, ModeSource::Emergency)
        } else if let Some(m) = self.drone {
            (m, ModeSource::Drone)
        } else {
            (ControlMode::Ados, ModeSource::Default)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_latch_holds_until_the_drone_echoes_elrs() {
        let mut t = ModeTracker::default();
        assert_eq!(t.effective(), (ControlMode::Ados, ModeSource::Default));
        t.report(ControlMode::Ados);
        t.emergency();
        t.report(ControlMode::Ados);
        assert_eq!(t.effective(), (ControlMode::Elrs, ModeSource::Emergency));
        t.report(ControlMode::Elrs);
        assert_eq!(t.effective(), (ControlMode::Elrs, ModeSource::Drone));
        t.report(ControlMode::Ados);
        assert_eq!(t.effective(), (ControlMode::Ados, ModeSource::Drone));
    }
}
