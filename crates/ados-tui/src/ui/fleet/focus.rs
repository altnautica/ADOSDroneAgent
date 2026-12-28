//! The drones this page holds in focus. A focus is a lease the ground station
//! drops when it is not renewed, so a console that goes away never keeps a
//! drone at full quality.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::{ACTION_TIMEOUT, ROUTE};
use crate::api_path::seg;
use crate::app::Core;
use crate::worker::{Purpose, Request};

/// How long the ground station keeps a focus nobody renews.
const TTL_S: u64 = 15;
/// How often a held focus is renewed: twice more before it would lapse.
const RENEW_EVERY: Duration = Duration::from_secs(5);

/// One held focus.
struct Lease {
    device_id: String,
    renew_at: Instant,
}

pub(super) struct Focus {
    /// Names this console to the ground station.
    holder: String,
    leases: Vec<Lease>,
}

impl Default for Focus {
    fn default() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        Self {
            holder: format!("tui-{:x}-{nanos:x}", std::process::id()),
            leases: Vec::new(),
        }
    }
}

impl Focus {
    pub fn holds(&self, device_id: &str) -> bool {
        self.leases.iter().any(|l| l.device_id == device_id)
    }

    /// Ask for `device_id` in focus; `tag` tells a first ask from a renewal.
    fn ask(&self, core: &mut Core, tag: &'static str, device_id: &str) {
        core.submit(
            Request::new(
                "POST",
                "/api/v1/ground-station/fleet/focus",
                ROUTE,
                Purpose::Page {
                    tag,
                    data: json!({ "device_id": device_id }),
                },
            )
            .body(json!({"device_id": device_id, "holder": self.holder, "ttl_s": TTL_S}))
            .timeout(ACTION_TIMEOUT),
        );
    }

    pub fn request(&self, core: &mut Core, device_id: &str) {
        self.ask(core, "focus", device_id);
    }

    /// The ground station granted the focus: keep it from here on.
    pub fn keep(&mut self, now: Instant, device_id: &str) {
        self.forget(device_id);
        self.leases.push(Lease {
            device_id: device_id.to_string(),
            renew_at: now + RENEW_EVERY,
        });
    }

    /// Stop renewing the focus of a drone that has left the fleet.
    pub fn forget(&mut self, device_id: &str) {
        self.leases.retain(|l| l.device_id != device_id);
    }

    /// Give the focus back. One the ground station took for another drone is
    /// given back too: until then it refuses this console that drone.
    pub fn release(&mut self, core: &mut Core, device_id: &str) {
        self.forget(device_id);
        core.submit(Request::new(
            "DELETE",
            format!(
                "/api/v1/ground-station/fleet/focus?device_id={}&holder={}",
                seg(device_id),
                seg(&self.holder)
            ),
            ROUTE,
            Purpose::Page {
                tag: "focus_release",
                data: Value::Null,
            },
        ));
    }

    pub fn release_all(&mut self, core: &mut Core) {
        for lease in std::mem::take(&mut self.leases) {
            self.release(core, &lease.device_id);
        }
    }

    /// Renew every lease that is due.
    pub fn renew(&mut self, core: &mut Core) {
        let now = core.now;
        let mut due = Vec::new();
        for lease in self.leases.iter_mut().filter(|l| l.renew_at <= now) {
            lease.renew_at = now + RENEW_EVERY;
            due.push(lease.device_id.clone());
        }
        for id in due {
            self.ask(core, "focus_renew", &id);
        }
    }

    /// Make every lease due, so a test need not wait for one.
    #[cfg(test)]
    pub fn expire(&mut self, now: Instant) {
        self.leases.iter_mut().for_each(|l| l.renew_at = now);
    }
}
