//! An operator's stop, or a lost link, while the setup wizard's take-off is
//! still on the ground. There is nothing to hold or land yet: the wizard
//! spins its lift-off down and disarms, and ends the tuning flight itself
//! once it has. Handing the vehicle back before that would leave motors
//! running at take-off thrust under a hold.

use ados_protocol::pilot::Owner;

use super::Pilot;
use crate::liftoff::Stop;

/// The wizard's take-off on the ground, and what was asked of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct SetupLift {
    on_ground: bool,
    asked: Option<Ask>,
}

/// What asked the wizard to stop its lift-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ask {
    /// Pause or Take control: the pilot holds should it be in the air.
    Hold,
    Land,
    Return,
    LinkLoss,
}

impl Ask {
    /// The stop an operator action asks for, `None` for any other action.
    pub(super) fn of_action(name: &str) -> Option<Self> {
        match name {
            "pause" | "take_control" => Some(Self::Hold),
            "land" => Some(Self::Land),
            "rth" => Some(Self::Return),
            _ => None,
        }
    }
}

impl SetupLift {
    /// The setup engine's report: its take-off is (or is no longer) on the
    /// ground.
    pub fn report(&mut self, on_ground: bool) {
        if on_ground && !self.on_ground {
            self.asked = None;
        }
        self.on_ground = on_ground;
    }

    /// The stop the setup engine is to make, until the tuning flight ends.
    pub fn stop(&self) -> Option<Stop> {
        self.asked.map(|a| match a {
            Ask::LinkLoss => Stop::Link,
            Ask::Hold | Ask::Land | Ask::Return => Stop::Operator,
        })
    }
}

impl Pilot {
    /// Ask the wizard to stop its lift-off. False when none is on the
    /// ground.
    pub(super) fn stop_setup_lift(&mut self, ask: Ask) -> bool {
        if self.owner() != Owner::Tuning || !self.setup_lift.on_ground {
            return false;
        }
        self.setup_lift.asked.get_or_insert(ask);
        true
    }

    /// The tuning flight ended. The stop reached a lift-off that had just
    /// left the ground: what was asked for is flown now.
    pub(super) fn finish_setup_stop(&mut self, asked: SetupLift, now_ms: u64) {
        if !self.fc.armed || self.fc.landed() || self.fc_failsafe {
            return;
        }
        let _ = match asked.asked {
            Some(Ask::Land) => self.do_land(now_ms),
            Some(Ask::Return) => self.do_rth("operator", now_ms),
            Some(Ask::LinkLoss) => self.fly_link_loss(now_ms),
            // The end of a tuning flight holds already.
            Some(Ask::Hold) | None => Ok(()),
        };
    }
}
