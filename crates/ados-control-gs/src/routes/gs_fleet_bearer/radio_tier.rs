//! Telling each drone what to send over the long-range radio.
//!
//! Every drone the radio hears is held to a tier of its own for that link,
//! apart from the one its hotspot viewers get, whether it ever joined a hotspot
//! or not. The lease goes over the hotspot while the drone answers there and
//! over the relay otherwise. Airtime is why it is long, and why it is sent again
//! only when it changes or is half through. A drone whose lease runs out decides
//! by itself: the least while it has Wi-Fi, `low` without.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_control_core::state::AppState;
use ados_groundlink::FleetSlot;
use ados_link_model::encoder::VideoTier;
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::routes::gs_fleet_members::actions::lane_to;
use crate::routes::gs_fleet_members::lane::Lane;
use crate::routes::gs_fleet_members::FleetControl;
use crate::routes::gs_fleet_quality::TierLease;

/// The lease's holder, apart from the hotspot tier's: a holder has one lease.
pub const RADIO_HOLDER: &str = "fleet-gs-radio";
const TTL: Duration = Duration::from_secs(120);
const RENEW: Duration = Duration::from_secs(45);
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// A drone with one encoder answers once the encoder has restarted.
const TIMEOUT: Duration = Duration::from_secs(10);
const TIER_PATH: &str = "/api/video/tier";

/// One task per registered drone.
#[derive(Default)]
pub struct RadioTiers {
    running: HashMap<String, (FleetSlot, JoinHandle<()>)>,
}

impl RadioTiers {
    /// Match the running tasks to the registry: a drone whose registration
    /// changed starts over.
    pub fn reconcile(
        &mut self,
        slots: &[FleetSlot],
        state: &AppState,
        control: &Arc<FleetControl>,
    ) {
        self.running.retain(|_, (slot, task)| {
            let keep = slots.contains(slot) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for slot in slots {
            let id = slot.device_id.clone();
            self.running.entry(id).or_insert_with(|| {
                let (state, control) = (state.clone(), Arc::clone(control));
                let drone = slot.clone();
                let lane = move |control: &FleetControl| lane_to(&state, control, &drone);
                let task = tokio::spawn(hold(slot.device_id.clone(), control, lane));
                (slot.clone(), task)
            });
        }
    }
}

impl Drop for RadioTiers {
    fn drop(&mut self) {
        for (_, task) in self.running.values() {
            task.abort();
        }
    }
}

/// Keep `device_id` at the tier `control` plans for it, over whatever `lane` is
/// open. Never returns.
pub(crate) async fn hold(
    device_id: String,
    control: Arc<FleetControl>,
    lane: impl Fn(&FleetControl) -> Option<Lane>,
) {
    let mut lease = TierLease::renewed_every(RENEW);
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(tier) = control.radio_tier(&device_id) else {
            continue;
        };
        if lease.due(tier, false, Instant::now()).is_none() {
            continue;
        }
        let Some(lane) = lane(&control) else {
            continue;
        };
        match lane.post(TIER_PATH, &request(tier), TIMEOUT).await {
            Ok(answer) if answer.ok() => {
                lease.taken(tier, None, Instant::now());
                let says = answer.body.get("radio_tier").and_then(Value::as_str);
                control.note_radio_sends(&device_id, says.and_then(VideoTier::parse));
            }
            other => {
                lease.failed(Instant::now());
                let why = other.map_or_else(|e| e, |answer| answer.reason());
                tracing::debug!(%device_id, %tier, error = %why, "fleet_radio_tier_not_taken");
            }
        }
    }
}

fn request(tier: VideoTier) -> Value {
    json!({
        "holder": RADIO_HOLDER,
        "radio": true,
        "tier": tier,
        "ttl_s": TTL.as_secs(),
    })
}
