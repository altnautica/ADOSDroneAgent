//! Frames a consumer of the FC fan-out lost because it fell behind it.
//!
//! The fan-out is a bounded broadcast: a consumer that lags past its capacity
//! skips the oldest frames and carries on. Each edge counts what it skipped, so
//! telemetry lost on the way out is visible in the state snapshot.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

/// The consumers counted, one per edge.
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

/// Cumulative frames skipped, per edge.
#[derive(Debug, Default)]
pub struct LaggedFrames([AtomicU64; 6]);

impl LaggedFrames {
    /// `skipped` frames were lost to `edge`.
    pub fn add(&self, edge: Edge, skipped: u64) {
        self.0[edge as usize].fetch_add(skipped, Ordering::Relaxed);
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
