//! The swarm layer's velocities on their way to the pilot, and whether the
//! pilot flies them: it answers each goal, and while it refuses, the beacon
//! must not tell the fleet the swarm flies this vehicle.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use ados_protocol::pilot;

use super::PilotLink;

/// An answer stands this long: several of the layer's goals.
const ANSWER_MS: u64 = 1000;
/// The refusal while the operator has the vehicle.
const OPERATOR_HOLD: &str = "operator_hold";

/// Why the pilot does not fly the swarm's goals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwarmRefusal {
    /// The operator took the vehicle.
    Operator,
    /// Anything else: it returns, holds or flies for someone else.
    Held,
}

/// The pilot's newest answer to a goal.
#[derive(Debug, Default)]
pub(super) struct SwarmAnswer {
    /// 0 accepted, 1 refused, 2 refused for the operator.
    code: AtomicU8,
    at_ms: AtomicU64,
}

impl PilotLink {
    /// A velocity goal from the swarm layer.
    pub fn send_swarm(&self, vel: [f32; 3], yaw: Option<f32>) {
        self.send(&pilot::Request::SwarmGoal {
            vn: vel[0],
            ve: vel[1],
            vd: vel[2],
            yaw,
        });
    }

    /// An `action_result` off the pilot socket; only a swarm goal's counts.
    pub fn on_action_result(&self, body: &rmpv::Value) {
        let field = |name: &str| {
            let entries = body.as_map()?;
            let hit = entries.iter().find(|(k, _)| k.as_str() == Some(name));
            hit.map(|(_, v)| v)
        };
        if field("name").and_then(rmpv::Value::as_str) != Some(pilot::SWARM_GOAL_OP) {
            return;
        }
        let ok = field("ok").and_then(rmpv::Value::as_bool) == Some(true);
        let err = field("err").and_then(rmpv::Value::as_str);
        let code = match err {
            _ if ok => 0,
            Some(OPERATOR_HOLD) => 2,
            _ => 1,
        };
        self.swarm.at_ms.store(self.live_ms(), Ordering::Relaxed);
        if self.swarm.code.swap(code, Ordering::Relaxed) != code {
            tracing::info!(accepted = ok, reason = err, "pilot_swarm_goal_answer");
        }
    }

    /// The pilot owns motion and refuses the swarm's goals.
    pub fn swarm_refusal(&self) -> Option<SwarmRefusal> {
        let age = self
            .live_ms()
            .saturating_sub(self.swarm.at_ms.load(Ordering::Relaxed));
        if age > ANSWER_MS || !self.gating() {
            return None;
        }
        match self.swarm.code.load(Ordering::Relaxed) {
            0 => None,
            2 => Some(SwarmRefusal::Operator),
            _ => Some(SwarmRefusal::Held),
        }
    }
}
