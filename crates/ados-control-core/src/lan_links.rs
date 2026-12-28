//! Which fleet drones answer over the ground station's own hotspot right now.
//!
//! The fleet registry says how to reach a drone over the hotspot; this says
//! whether it is there. One task marks a drone each time it answers a poll, and
//! every route that has to choose between the hotspot and the radio reads the
//! same answer.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;

/// A drone that has not answered for this long is not on the hotspot.
pub const LAN_LIVE_WINDOW: Duration = Duration::from_secs(5);

/// When each drone last answered over the hotspot, by device id. Cheap to
/// clone: every clone shares one table.
#[derive(Clone, Debug, Default)]
pub struct LanLinks {
    heard: Arc<RwLock<HashMap<String, Instant>>>,
}

impl LanLinks {
    /// `device_id` answered over the hotspot at `at`.
    pub fn mark(&self, device_id: &str, at: Instant) {
        let mut heard = self.heard.write();
        match heard.get_mut(device_id) {
            Some(last) => *last = at,
            None => {
                heard.insert(device_id.to_string(), at);
            }
        }
    }

    /// Forget every drone `keep` refuses, so a removed drone leaves no entry.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.heard.write().retain(|id, _| keep(id));
    }

    /// How long ago `device_id` last answered; `None` when it never has.
    pub fn age(&self, device_id: &str) -> Option<Duration> {
        self.heard.read().get(device_id).map(Instant::elapsed)
    }

    /// Whether `device_id` answered over the hotspot within [`LAN_LIVE_WINDOW`].
    pub fn is_live(&self, device_id: &str) -> bool {
        self.age(device_id).is_some_and(|age| age < LAN_LIVE_WINDOW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drone_is_live_only_inside_the_window_and_only_once_heard() {
        let links = LanLinks::default();
        assert!(!links.is_live("drone-0001"));
        links.mark("drone-0001", Instant::now());
        assert!(
            links.clone().is_live("drone-0001"),
            "clones share the table"
        );
        links.mark("drone-0001", Instant::now() - LAN_LIVE_WINDOW);
        assert!(!links.is_live("drone-0001"));
        links.retain(|id| id != "drone-0001");
        assert_eq!(links.age("drone-0001"), None);
    }
}
