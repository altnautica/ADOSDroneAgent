//! The mission the FC flies, as the pilot publishes it: its progress, the
//! items skipped and a stall.

use serde::{Deserialize, Serialize};

/// FC mission state, computed by the router (`mission` of the vehicle state)
/// and copied here. `seq`, `total` and `age_ms` are null until the FC has
/// reported MISSION_CURRENT, as on the router's wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mission {
    pub state: String,
    pub seq: Option<u32>,
    pub total: Option<u32>,
    pub item_reached: Option<u32>,
    pub id: Option<u32>,
    pub source: String,
    pub age_ms: Option<u64>,
    pub landing_seq: bool,
    /// The active item's target, from the router's mirror at `seq`: the item
    /// position in the FC's local NED frame when it has one. Omitted while
    /// the mirror holds no item at `seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<MissionTarget>,
    /// Items the pilot skipped this mission (coverage gaps to re-fly),
    /// oldest first. Omitted while empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<MissionGap>,
}

/// The mission item the FC flies now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissionTarget {
    pub seq: u32,
    /// MAV_CMD of the item.
    pub cmd: u16,
    /// The item position in the FC's local NED frame, metres; `None` for an
    /// item without a position (DELAY, DO_*), a zero position (hold here), a
    /// terrain-relative altitude or before the vehicle's own global position
    /// is known.
    #[serde(default)]
    pub ned: Option<[f64; 3]>,
    /// A loiter item's radius, metres (`None` for other items).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_m: Option<f64>,
}

/// One skipped mission item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionGap {
    pub seq: u32,
    /// `stall_timeout` (skipped after the countdown), `stall_operator`, or
    /// skipped at once as proven unreachable: `unreachable_inside_obstacle`
    /// (the waypoint lies inside a seen obstacle) or `unreachable_no_path`
    /// (no route to it within 200 m, unknown space counted passable).
    pub reason: String,
    /// Wall-clock epoch ms of the skip.
    pub at_ms: u64,
}

/// A mission or return that stopped making progress: the vehicle holds and
/// the operator chooses. Persistent while it lasts (the banner is a 3 s slot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissionStall {
    /// `mission` (no progress to a waypoint) or `return` (a blocked return).
    pub kind: String,
    /// The mission item stalled on; `None` for a return.
    #[serde(default)]
    pub seq: Option<u32>,
    /// The item's label as the plan shows it; `None` for a return.
    #[serde(default)]
    pub wp_label: Option<String>,
    /// Wall-clock epoch ms the stall was raised.
    pub since_ms: u64,
    /// Seconds until the automatic action: the skip for a mission, the
    /// landing for a return. `None`: no countdown, the vehicle holds until
    /// the operator answers.
    #[serde(default)]
    pub skip_in_s: Option<f64>,
    /// Seconds until the vehicle returns home along its flown path
    /// (SmartRTL) on its own: a mission held for the operator in a confined
    /// place that no operator has answered. On a position the pilot does not
    /// vouch for at that moment it lands in place instead. `None`: no such
    /// countdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_in_s: Option<f64>,
    /// The no-progress window that raised it, seconds.
    pub window_s: f64,
}
