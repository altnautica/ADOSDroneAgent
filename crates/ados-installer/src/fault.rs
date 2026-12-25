//! Kill points for the upgrade tests.
//!
//! The code that changes an installed node calls [`point`] between its steps.
//! In a normal build that is nothing. In a unit test `kill_after` stops the
//! code at the n-th point, the way a killed installer stops, so a test can
//! interrupt an upgrade at every point and check what the next run makes of it.

/// A place where the installer may be killed. Does nothing outside tests.
#[cfg(not(test))]
#[inline(always)]
pub(crate) fn point() {}

#[cfg(test)]
pub(crate) use armed::{kill_after, point};

#[cfg(test)]
mod armed {
    use std::cell::Cell;
    use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

    /// The unwind payload of a simulated kill.
    struct Killed;

    thread_local! {
        static LEFT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    pub(crate) fn point() {
        LEFT.with(|left| match left.get() {
            Some(0) => {
                left.set(None);
                // `resume_unwind` skips the panic hook, so a kill prints nothing.
                resume_unwind(Box::new(Killed));
            }
            Some(n) => left.set(Some(n - 1)),
            None => {}
        });
    }

    /// Run `work`, killing it at its point number `points` (from zero). `None`
    /// when it was killed, its value when it finished first.
    pub(crate) fn kill_after<T>(points: usize, work: impl FnOnce() -> T) -> Option<T> {
        LEFT.with(|left| left.set(Some(points)));
        let out = catch_unwind(AssertUnwindSafe(work));
        LEFT.with(|left| left.set(None));
        match out {
            Ok(value) => Some(value),
            Err(payload) if payload.is::<Killed>() => None,
            Err(payload) => resume_unwind(payload),
        }
    }
}
