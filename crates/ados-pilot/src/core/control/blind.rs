//! The FC flies a mission or a return and the lidar has gone quiet: the
//! pilot's brake sees nothing, and the FC flies on at its own speed. A
//! mission holds until the scans are back. A return is not stopped, since
//! the way home was flown out already and the battery may be why it is
//! flown: it slows to the confined cap ([`super::Route`]'s speed cap) and
//! says so.

use ados_protocol::pilot::AvoidState;

use super::supervisor::Resume;
use super::HOLD_OBSTACLE_STALE;
use crate::core::Pilot;
use crate::flows::banner;

/// The obstacle data may be stale this long before the pilot acts on the
/// FC's flight, ms: one missed scan slows nothing.
const BLIND_ACT_MS: u64 = 1000;
/// MAVLink severity of the alert: WARNING.
const ALERT_SEVERITY: u8 = 4;

/// The FC's flight without obstacle data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Blind {
    since: Option<u64>,
    /// A return is slowed until the scans are back.
    pub slow: bool,
}

impl Blind {
    /// One tick with the obstacle data `stale`; true once it has been for
    /// [`BLIND_ACT_MS`].
    fn update(&mut self, stale: bool, now_ms: u64) -> bool {
        if !stale {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now_ms);
        now_ms.saturating_sub(since) >= BLIND_ACT_MS
    }
}

impl Pilot {
    /// The FC flies `watch` with its obstacle data in `state` (`None`:
    /// fresh, or avoidance off). A vehicle with no lidar at all is not
    /// blind: it never saw anything the FC's flight counted on.
    pub(super) fn watch_blind(&mut self, watch: Resume, state: Option<AvoidState>, now_ms: u64) {
        let stale = state == Some(AvoidState::Stale);
        if !self.sup.blind.update(stale, now_ms) || self.sup.blind.slow {
            return;
        }
        let (taken, key) = match watch {
            Resume::Mission => {
                self.supervise_hold(watch, HOLD_OBSTACLE_STALE, now_ms);
                ("hold", "pilot.banner.mission_blind_hold")
            }
            Resume::Return => {
                self.sup.blind.slow = true;
                ("slow", "pilot.banner.return_blind_slow")
            }
        };
        tracing::warn!(target: "ados_pilot", taken, "pilot_blind_flight");
        self.fc.push_statustext(
            ALERT_SEVERITY,
            crate::batt_failsafe::spec(key).to_owned(),
            now_ms,
        );
        // A low-battery return says why it flies home. That it is slow as well
        // is in the alert and the speed cap.
        if watch == Resume::Mission || self.fs.low_batt_action.is_none() {
            self.banner = Some(banner(key, &[], now_ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_data_acts_after_a_second_and_a_fresh_scan_starts_over() {
        let mut b = Blind::default();
        assert!(!b.update(true, 5_000));
        assert!(!b.update(true, 5_999));
        assert!(b.update(true, 6_000));
        b.slow = true;
        assert!(!b.update(false, 6_020));
        assert_eq!(b, Blind::default());
        assert!(!b.update(true, 6_040));
        assert!(!b.update(true, 7_020));
    }
}
