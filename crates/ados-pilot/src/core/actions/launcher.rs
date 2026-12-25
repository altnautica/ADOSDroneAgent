//! The launch sequence's state: the running [`Launch`], its supervised
//! lift-off, and the FC setup before arming ([`crate::liftoff::Prep`]). Pure
//! state and queries; the pilot drives the steps and owns the I/O
//! (`launch.rs`, `liftoff.rs`).

use crate::flows::{Launch, LaunchStep};
use crate::liftoff::prep::{PrepCmd, Prepared};
use crate::liftoff::{Liftoff, Stop, Supervision};

/// The launch the pilot runs, if any.
#[derive(Debug, Default)]
pub(in crate::core) struct Launcher {
    run: Option<Launch>,
}

impl Launcher {
    pub fn get(&self) -> Option<&Launch> {
        self.run.as_ref()
    }

    pub fn get_mut(&mut self) -> Option<&mut Launch> {
        self.run.as_mut()
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// Take the launch out to drive it; [`Self::set`] puts it back.
    pub fn take(&mut self) -> Option<Launch> {
        self.run.take()
    }

    pub fn set(&mut self, l: Launch) {
        self.run = Some(l);
    }

    pub fn clear(&mut self) {
        self.run = None;
    }

    /// A launch still short of its after-takeoff action's end.
    pub fn unfinished(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|l| l.step != LaunchStep::Done)
    }

    /// A launch whose after-takeoff action is `after` and done.
    pub fn done_into(&self, after: &str) -> bool {
        self.run
            .as_ref()
            .is_some_and(|l| l.after == after && l.step == LaunchStep::Done)
    }

    /// The launch is still taking off: checks, arming or the climb.
    pub fn taking_off(l: &Launch) -> bool {
        matches!(
            l.step,
            LaunchStep::Checks | LaunchStep::Arm | LaunchStep::Takeoff
        )
    }

    /// The running lift-off, if the launch is supervised and lifting.
    pub fn liftoff_mut(&mut self) -> Option<&mut Liftoff> {
        self.run.as_mut().and_then(|l| Self::liftoff_of_mut(l))
    }

    /// The operator paused or stopped while the lift-off is still on the
    /// ground: it stops (and the spin-down disarms). `true` when it did.
    pub fn operator_stop(&mut self) -> bool {
        let Some(lo) = self.liftoff_mut() else {
            return false;
        };
        if !lo.on_ground() {
            return false;
        }
        lo.stop(Stop::Operator);
        true
    }

    /// A launch at the arming step, supervised when the lift-off applies.
    pub fn arming(l: Launch, supervised: bool, now_ms: u64) -> Launch {
        Launch {
            step: LaunchStep::Arm,
            step_ms: now_ms,
            cmd: None,
            supervised: supervised.then(Supervision::default),
            ..l
        }
    }

    /// The lift-off of a launch, if supervised and lifting.
    pub fn liftoff_of(l: &Launch) -> Option<&Liftoff> {
        l.supervised.as_ref().and_then(|s| s.liftoff.as_ref())
    }

    pub fn liftoff_of_mut(l: &mut Launch) -> Option<&mut Liftoff> {
        l.supervised.as_mut().and_then(|s| s.liftoff.as_mut())
    }

    /// The launch's lift-off stopped (on the ground or tipping).
    pub fn stopped(l: &Launch) -> bool {
        Self::liftoff_of(l).is_some_and(|lo| lo.stopped().is_some())
    }

    /// The launch's lift-off ended in its own spin-down, or in the FC's
    /// landing after a lost position.
    pub fn ended_itself(l: &Launch) -> bool {
        Self::stopped(l) || Self::liftoff_of(l).is_some_and(Liftoff::lost_position)
    }

    /// The launch's lift-off handed over to the position climb.
    pub fn handed_over(l: &Launch) -> bool {
        Self::liftoff_of(l).is_some_and(Liftoff::handed_over)
    }

    /// Before arming: one step of the FC setup ([`crate::liftoff::Prep`])
    /// against the FC's parameters. `Ok(None)` once the FC reports it (or
    /// the launch is not supervised), `Ok(Some(cmds))` to send while it is
    /// pending, `Err` with the launch's error once it timed out.
    pub fn prepare(
        l: &mut Launch,
        now_ms: u64,
        params: impl Fn(&str) -> Option<f32>,
    ) -> Result<Option<Vec<PrepCmd>>, String> {
        let Some(s) = l.supervised.as_mut() else {
            return Ok(None);
        };
        match s.prep.step(now_ms, params)? {
            Prepared::Ready => Ok(None),
            Prepared::Pending(cmds) => Ok(Some(cmds)),
        }
    }
}
