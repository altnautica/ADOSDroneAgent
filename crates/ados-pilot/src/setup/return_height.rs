//! The return height a swarm gives this vehicle's slot, kept on the FC while
//! it is a member: members sent home together then cross at different heights.
//! The FC's own height is journaled and goes back once the vehicle is no
//! member any more. Written on the ground only.

use super::*;

/// The copter's return height above home, and its unit per metre: newer
/// firmware first.
const NAMES: [(&str, f32); 2] = [("RTL_ALT_M", 1.0), ("RTL_ALT", 100.0)];

impl Engine {
    /// Every tick: keep the slot's return height, or put the FC's own back.
    pub(super) fn keep_return_height(&mut self, now: u64) {
        let copter = self
            .adapter()
            .is_some_and(|a| a.fw == Fw::ArduPilot && a.class == Class::Multirotor);
        if !copter
            || self.uid.is_none()
            || self.fc.armed
            || !self.fc.link_alive(now)
            || self.running()
            || self.reverting()
            || now < self.journal_retry_ms
        {
            return;
        }
        let Some((name, per_m)) = NAMES.into_iter().find(|(n, _)| self.params.has(n)) else {
            return;
        };
        match self.inputs.return_layer_m {
            // To the centimetre both units keep.
            Some(m) => {
                let value = (m * 100.0).round() / 100.0 * per_m;
                self.params.stand(name, value, now);
            }
            None if self.params.stands(name) => self.params.put_back(name),
            None => {}
        }
    }
}
