//! Fleet orders on the bus: the frame that carries them, this node's copy, and
//! when to send it again.
//!
//! The rules (epochs, the stop latch, expiry) are `ados_swarm::fleet`'s. What is
//! added here:
//!
//! - **The frame.** A node broadcasts its whole order state, sealed like a beacon
//!   under the fleet key. A node on the cold-start key, which anyone can derive,
//!   neither sends nor takes orders.
//! - **Repeating.** The medium loses frames, so an order is repeated for
//!   [`RESEND_FOR`] after it was issued, and after that for as long as any peer's
//!   beacon shows it holds different orders. Every node does this, so a drone the
//!   ground station cannot reach is told by one that can hear both.
//! - **Persistence.** The latch and the epochs survive a restart: a stopped
//!   aircraft whose companion reboots is still stopped, and a frame captured
//!   earlier is still old. A directive is not kept, so the node holds until it is
//!   given a new one.

use std::path::Path;
use std::time::{Duration, Instant};

use ados_link_model::config::FLEET_MAX_SLOTS;
use ados_swarm::{
    Directive, FleetOrders, FleetState, FormationName, GeoPoint, Merged, SlotSet, SwarmMode,
};
use serde::{Deserialize, Serialize};

/// The orders frame's exact body length.
pub const ORDERS_WIRE_LEN: usize = 35;

/// How long an order is repeated after this node issued it, whoever is heard.
pub const RESEND_FOR: Duration = Duration::from_secs(10);

/// Where the latch and the epochs persist across restarts.
pub const ORDERS_STATE_PATH: &str = "/var/lib/ados/swarmbus-orders.json";

/// Schema version of the persisted state.
const ORDERS_STATE_VERSION: u16 = 1;

const FLAG_STOPPED: u8 = 1 << 0;
const FLAG_DIRECTIVE: u8 = 1 << 1;
const FLAG_GOAL: u8 = 1 << 2;

/// Serialize `orders` to the exact [`ORDERS_WIRE_LEN`] bytes, little-endian.
pub fn encode(orders: &FleetOrders) -> [u8; ORDERS_WIRE_LEN] {
    let mut out = [0u8; ORDERS_WIRE_LEN];
    out[0..4].copy_from_slice(&orders.latch_epoch.to_le_bytes());
    out[4..8].copy_from_slice(&orders.directive_epoch.to_le_bytes());
    let mut flags = if orders.stopped { FLAG_STOPPED } else { 0 };
    if let Some((d, left)) = &orders.directive {
        flags |= FLAG_DIRECTIVE;
        out[9] = d.mode.as_code();
        out[10] = d.formation.as_code();
        out[11..15].copy_from_slice(&((d.spacing_m * 100.0).round() as u32).to_le_bytes());
        out[15..19].copy_from_slice(&d.slots.bits().to_le_bytes());
        let left_ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
        out[19..23].copy_from_slice(&left_ms.to_le_bytes());
        if let Some(g) = &d.goal {
            flags |= FLAG_GOAL;
            out[23..27].copy_from_slice(&ados_swarm::geo::deg_to_e7(g.lat_deg).to_le_bytes());
            out[27..31].copy_from_slice(&ados_swarm::geo::deg_to_e7(g.lon_deg).to_le_bytes());
            out[31..35].copy_from_slice(&((g.alt_msl_m * 10.0).round() as i32).to_le_bytes());
        }
    }
    out[8] = flags;
    out
}

/// Parse an orders body. `None` for any other length, or a behaviour or shape
/// this build does not know: a message from a newer build, never half read.
pub fn decode(buf: &[u8]) -> Option<FleetOrders> {
    let buf: &[u8; ORDERS_WIRE_LEN] = buf.try_into().ok()?;
    let u32_at = |i: usize| u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
    let flags = buf[8];
    let directive = if flags & FLAG_DIRECTIVE != 0 {
        let goal = (flags & FLAG_GOAL != 0).then(|| GeoPoint {
            lat_deg: ados_swarm::geo::e7_to_deg(u32_at(23) as i32),
            lon_deg: ados_swarm::geo::e7_to_deg(u32_at(27) as i32),
            alt_msl_m: f64::from(u32_at(31) as i32) / 10.0,
        });
        let d = Directive {
            mode: SwarmMode::from_code(buf[9])?,
            formation: FormationName::from_code(buf[10])?,
            spacing_m: f64::from(u32_at(11)) / 100.0,
            goal,
            slots: SlotSet::from_bits(u32_at(15)),
        };
        Some((d, Duration::from_millis(u64::from(u32_at(19)))))
    } else {
        None
    };
    Some(FleetOrders {
        latch_epoch: u32_at(0),
        stopped: flags & FLAG_STOPPED != 0,
        directive_epoch: u32_at(4),
        directive,
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct Persisted {
    version: u16,
    latch_epoch: u32,
    stopped: bool,
    directive_epoch: u32,
}

/// This node's fleet orders, when to repeat them, and whether they are on disk.
#[derive(Debug, Default)]
pub struct OrderBook {
    state: FleetState,
    resend_until: Option<Instant>,
    unsaved: bool,
}

impl OrderBook {
    /// The orders persisted at `path`. An absent file is a node that was never
    /// given any; an unreadable or malformed one is logged and starts empty, and
    /// the first peer heard brings it up to date.
    pub fn load(path: &Path) -> Self {
        let text = match std::fs::read(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                tracing::error!(path = %path.display(), error = %e, "swarm_orders_state_unreadable");
                return Self::default();
            }
        };
        let p: Persisted = match serde_json::from_slice(&text) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(path = %path.display(), error = %e, "swarm_orders_state_malformed");
                return Self::default();
            }
        };
        ados_protocol::sidecar::check_sidecar_version(
            "swarmbus-orders",
            p.version,
            ORDERS_STATE_VERSION,
        );
        Self {
            state: FleetState::restored(p.latch_epoch, p.stopped, p.directive_epoch),
            ..Self::default()
        }
    }

    /// The serialized state when it changed since the last call, `None` when it
    /// did not. A caller whose write then fails hands it back with
    /// [`Self::mark_unsaved`].
    pub fn take_unsaved(&mut self) -> Option<Vec<u8>> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        serde_json::to_vec(&Persisted {
            version: ORDERS_STATE_VERSION,
            latch_epoch: self.state.latch_epoch(),
            stopped: self.state.stopped(),
            directive_epoch: self.state.directive_epoch(),
        })
        .ok()
    }

    /// Re-flag the state as unsaved after a failed write.
    pub fn mark_unsaved(&mut self) {
        self.unsaved = true;
    }

    /// The orders held.
    pub fn state(&self) -> &FleetState {
        &self.state
    }

    /// Take whatever is newer in a peer's orders.
    pub fn merge(&mut self, heard: &FleetOrders, now: Instant) -> Merged {
        let merged = self.state.merge(heard, now);
        self.unsaved |= merged.any();
        merged
    }

    /// Latch a stop, or release it, and return the epoch it was issued under.
    /// `heard` is the highest epoch any peer reported, `floor` a lower bound that
    /// rises with time.
    pub fn latch(&mut self, stop: bool, heard: u32, floor: u32, now: Instant) -> u32 {
        let epoch = if stop {
            self.state.stop(heard, floor)
        } else {
            self.state.release(heard, floor)
        };
        self.issued(now);
        epoch
    }

    /// Issue `directive` for `ttl`. `None` while the fleet is stopped.
    pub fn direct(
        &mut self,
        directive: Directive,
        ttl: Duration,
        heard: u32,
        floor: u32,
        now: Instant,
    ) -> Option<u32> {
        let epoch = self.state.direct(directive, ttl, heard, floor, now)?;
        self.issued(now);
        Some(epoch)
    }

    fn issued(&mut self, now: Instant) {
        self.unsaved = true;
        self.resend_until = Some(now + RESEND_FOR);
    }

    /// Whether to broadcast the orders now. `peers` are the epoch and the stop
    /// latch each neighbour last beaconed.
    pub fn due(&self, now: Instant, mut peers: impl Iterator<Item = (u32, bool)>) -> bool {
        let held = (self.state.epoch(), self.state.stopped());
        held.0 > 0 && (self.resend_until.is_some_and(|t| now < t) || peers.any(|p| p != held))
    }
}

/// A directive as an operator's request states it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveRequest {
    /// The behaviour.
    pub mode: SwarmMode,
    /// The shape, the line when it is not given.
    #[serde(default)]
    pub formation: FormationName,
    /// The spacing, metres.
    #[serde(default = "default_spacing_m")]
    pub spacing_m: f64,
    /// Where the group goes.
    #[serde(default)]
    pub goal: Option<GeoPoint>,
    /// The slots it is for.
    pub slots: Vec<u8>,
    /// How long it holds, seconds.
    pub ttl_s: u32,
}

fn default_spacing_m() -> f64 {
    ados_swarm::formation::DEFAULT_SPACING_M
}

impl DirectiveRequest {
    /// The directive and how long it holds, or why it is refused.
    pub fn check(&self) -> Result<(Directive, Duration), &'static str> {
        if self.slots.is_empty()
            || self
                .slots
                .iter()
                .any(|s| !(1..=FLEET_MAX_SLOTS).contains(s))
        {
            return Err("slots must name at least one drone slot from 1 to 24");
        }
        if !(1.0..=1_000.0).contains(&self.spacing_m) {
            return Err("spacing_m must be from 1 to 1000");
        }
        if !(5..=600).contains(&self.ttl_s) {
            return Err("ttl_s must be from 5 to 600");
        }
        if let Some(g) = &self.goal {
            let placed = g.lat_deg != 0.0 || g.lon_deg != 0.0;
            if !placed || !(-90.0..=90.0).contains(&g.lat_deg) {
                return Err("goal.lat must be a latitude in degrees");
            }
            if !(-180.0..=180.0).contains(&g.lon_deg) {
                return Err("goal.lon must be a longitude in degrees");
            }
            if !(-500.0..=9_000.0).contains(&g.alt_msl_m) {
                return Err("goal.alt_msl_m must be a height above mean sea level in metres");
            }
        }
        let directive = Directive {
            mode: self.mode,
            formation: self.formation,
            spacing_m: self.spacing_m,
            goal: self.goal,
            slots: self.slots.iter().copied().collect(),
        };
        Ok((directive, Duration::from_secs(u64::from(self.ttl_s))))
    }
}

#[cfg(test)]
mod tests;
