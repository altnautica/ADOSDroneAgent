//! Which picture a decoded frame came from, and the timing that gives it.

use std::collections::VecDeque;

use ados_protocol::framebus::TIMEBASE_SIM;

use crate::ring::FrameTiming;
use crate::sei::{frame_id_in_sei, nal_type, starts_picture, WeFrameId, NAL_IDR, NAL_SPS};
use crate::trigger::CameraTriggers;

/// NAL type of a picture parameter set.
pub(super) const NAL_PPS: u8 = 8;
/// Pictures awaiting decode before the pairing is declared lost.
pub const MAX_PENDING: usize = 64;

/// The pairing of forwarded pictures with decoded frames, in order. Once
/// lost it stays lost: the stream must restart to realign.
#[derive(Debug, Default)]
pub struct Pairing {
    queue: VecDeque<Pending>,
    lost: bool,
}

/// The decoded frames no longer line up with the forwarded pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingLost;

impl Pairing {
    /// A picture went to the decoder.
    pub fn push(&mut self, p: Pending) {
        if self.lost {
            return;
        }
        if self.queue.len() >= MAX_PENDING {
            self.lost = true;
            self.queue.clear();
            return;
        }
        self.queue.push_back(p);
    }

    /// The picture a decoded frame came from.
    pub fn pop(&mut self) -> Result<Pending, PairingLost> {
        if self.lost {
            return Err(PairingLost);
        }
        self.queue.pop_front().ok_or_else(|| {
            self.lost = true;
            PairingLost
        })
    }
}

/// One access unit forwarded to the decoder, awaiting its decoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    pub id: Option<WeFrameId>,
    pub arrival_ns: u64,
}

/// The demux-side state: which NALs reach the decoder and which pictures
/// await a decoded frame.
#[derive(Debug, Default)]
pub struct AccessUnits {
    started: bool,
    next_id: Option<WeFrameId>,
    scratch: Vec<u8>,
}

impl AccessUnits {
    /// Account for one NAL; returns whether it goes to the decoder and the
    /// picture it starts, if any.
    pub fn on_nal(&mut self, nal: &[u8], arrival_ns: u64) -> (bool, Option<Pending>) {
        let kind = nal_type(nal);
        if let Some(id) = frame_id_in_sei(nal, &mut self.scratch) {
            self.next_id = Some(id);
        }
        if kind == NAL_IDR {
            self.started = true;
        }
        let forward = self.started || kind == NAL_SPS || kind == NAL_PPS;
        let picture = (self.started && starts_picture(nal)).then(|| Pending {
            id: self.next_id.take(),
            arrival_ns,
        });
        (forward, picture)
    }
}

/// The timing of a decoded frame from its access unit.
pub fn frame_timing(
    pending: Option<Pending>,
    now_ns: u64,
    triggers: Option<&mut CameraTriggers>,
) -> FrameTiming {
    let Some(p) = pending else {
        return FrameTiming::host(now_ns);
    };
    let Some(id) = p.id else {
        return FrameTiming::host(p.arrival_ns);
    };
    let mut t = FrameTiming {
        ts_ns: p.arrival_ns,
        ts_sensor_ns: Some(id.sim_time_ns),
        exposure_ns: None,
        trigger_seq: Some(id.seq),
        timebase: TIMEBASE_SIM,
    };
    if let Some(rec) = triggers.and_then(|tr| tr.join(id.seq, p.arrival_ns)) {
        t.ts_ns = rec.t_mid_ns;
        if rec.exposure_ns > 0 {
            t.exposure_ns = Some(rec.exposure_ns);
        }
    }
    t
}
