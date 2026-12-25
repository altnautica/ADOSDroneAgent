//! How long the pilot's own work takes: the control loop's ticks, and the
//! plans made for it. A board too slow for the pilot shows here first.

/// Samples kept: the last ten seconds of ticks.
const KEPT: usize = 500;

/// The last [`KEPT`] samples, ms.
#[derive(Debug, Default)]
struct Window {
    ms: Vec<f32>,
    next: usize,
}

impl Window {
    fn push(&mut self, ms: f32) {
        if self.ms.len() < KEPT {
            self.ms.push(ms);
        } else {
            self.ms[self.next] = ms;
        }
        self.next = (self.next + 1) % KEPT;
    }

    /// The sample 99 % are no longer than; `None` without one.
    fn p99(&self) -> Option<f32> {
        let mut ms = self.ms.clone();
        let k = (ms.len() * 99).div_ceil(100).checked_sub(1)?;
        Some(*ms.select_nth_unstable_by(k, f32::total_cmp).1)
    }
}

#[derive(Debug, Default)]
pub struct Timing {
    ticks: Window,
    replans: Window,
}

impl Timing {
    /// One pass of the control loop took `ms`.
    pub fn tick(&mut self, ms: f32) {
        self.ticks.push(ms);
    }

    /// One plan took `ms` to make, on whichever thread made it.
    pub fn replan(&mut self, ms: f32) {
        self.replans.push(ms);
    }

    pub fn tick_p99(&self) -> Option<f32> {
        self.ticks.p99()
    }

    pub fn replan_p99(&self) -> Option<f32> {
        self.replans.p99()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_p99_is_of_the_last_samples_only() {
        let mut t = Timing::default();
        assert_eq!(t.tick_p99(), None);
        t.tick(4.0);
        assert_eq!(t.tick_p99(), Some(4.0));
        // One long tick in a hundred is not the p99, two are.
        for k in 0..KEPT {
            t.tick(if k % 100 == 0 { 50.0 } else { 1.0 });
        }
        assert_eq!(t.tick_p99(), Some(1.0));
        for k in 0..KEPT {
            t.tick(if k % 50 == 0 { 50.0 } else { 1.0 });
        }
        assert_eq!(t.tick_p99(), Some(50.0));
        for _ in 0..KEPT {
            t.tick(2.0);
        }
        assert_eq!((t.tick_p99(), t.replan_p99()), (Some(2.0), None));
    }
}
