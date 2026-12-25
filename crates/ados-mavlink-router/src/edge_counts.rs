//! Frame counts per client edge, for the state snapshot.
//!
//! Two things are counted per edge: frames a consumer of the FC fan-out lost
//! because it fell behind it (the fan-out is a bounded broadcast, so a consumer
//! past its capacity skips the oldest frames and carries on), and client frames
//! that never reached the flight controller.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

/// The edges counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// The MAVLink socket on the box.
    Ipc,
    /// The raw MSP socket on the box.
    Msp,
    Tcp,
    Udp,
    Ws,
    /// The route classifier: a frame it skips reaches no routed edge.
    Route,
}

/// Cumulative frames, per edge.
#[derive(Debug, Default)]
pub struct EdgeCounts([AtomicU64; 6]);

impl EdgeCounts {
    /// Count `frames` against `edge`.
    pub fn add(&self, edge: Edge, frames: u64) {
        self.0[edge as usize].fetch_add(frames, Ordering::Relaxed);
    }

    /// The counts by edge name, as the state snapshot carries them.
    pub fn to_value(&self) -> Value {
        let n = |e: Edge| self.0[e as usize].load(Ordering::Relaxed);
        json!({
            "ipc": n(Edge::Ipc),
            "msp": n(Edge::Msp),
            "tcp": n(Edge::Tcp),
            "udp": n(Edge::Udp),
            "ws": n(Edge::Ws),
            "route": n(Edge::Route),
        })
    }
}
