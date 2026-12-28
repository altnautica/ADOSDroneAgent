//! Vision detections in a form small enough for the radio's auxiliary lane.
//!
//! A drone whose only link is the radio cannot serve its detections WebSocket to
//! the ground station, and a [`DetectionBatch`] in msgpack or JSON costs a few
//! hundred bytes per box. This is the compact form that rides
//! [`AuxChannel::Detections`](crate::aux_mux::AuxChannel::Detections): sixteen
//! bytes per box. The drone encodes with [`RadioEncoder`], the ground station
//! rebuilds whole batches with one [`RadioDecoder`] per drone, and everything
//! past the ground station sees the batch shape a drone serves itself.
//!
//! ## Wire layout (little-endian)
//!
//! ```text
//!   header, 16 bytes
//!     0      version        u8   = 1
//!     1      source         u8   index of the camera (and model) of this datagram
//!     2      count          u8   boxes or table entries that follow
//!     3      kind           u8   0 boxes, 1 class names, 2 source names
//!     4..8   frame time     u32  the batch's ts_ms, low 32 bits (0 on a table)
//!     8..10  sequence       u16  per source, one per boxes datagram (0 on a table)
//!     10..12 frame width    u16  pixels (0 on a table)
//!     12..14 frame height   u16  pixels (0 on a table)
//!     14..16 epoch          u16  names the tables the indexes refer to
//!
//!   kind 0: count boxes, 16 bytes each
//!     0..8   x, y, w, h     u16  each, 0-65535 of the frame
//!     8..12  track          u32  0 = none
//!     12     class          u8   index into the class table
//!     13     confidence     u8   0-255
//!     14     state          u8   bits 0-1 track state, bits 2-3 lock state
//!     15     reserved       u8   = 0
//!
//!   kind 1, 2: count entries, back to back
//!     0      index          u8
//!     1      length         u8
//!     2..    text           UTF-8
//! ```
//!
//! The class table is one per drone. The source table names one source per
//! datagram: entry 0 is its `camera_id`, entry 1 its `model_id`.
//!
//! ## Why the epoch
//!
//! The lane loses datagrams, tables included. Within one epoch an index never
//! changes meaning, so an old table stays right and a missing entry only means a
//! numeric label. When the drone starts its tables over (a restart) it moves to
//! another epoch and the ground drops what it held, so a box is never given the
//! name an index had before. A newly loaded model only adds entries.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::aux_mux::AUX_MAX_PAYLOAD;
use crate::framebus::{DetectionBatch, DetectionBatchError, VISION_DETECTION_VERSION};

mod decoder;
mod encoder;

pub use decoder::RadioDecoder;
pub use encoder::RadioEncoder;

/// The wire version, the first byte of every datagram.
pub const DETECTIONS_RADIO_VERSION: u8 = 1;

/// Header bytes of every datagram.
pub const HEADER_LEN: usize = 16;

/// Bytes per box.
pub const BOX_LEN: usize = 16;

/// Most boxes one datagram carries; a fuller batch keeps the most confident.
pub const MAX_BOXES: usize = (AUX_MAX_PAYLOAD - HEADER_LEN) / BOX_LEN;

/// Least time between two boxes datagrams of one camera (5 Hz).
pub const MIN_SEND_INTERVAL: Duration = Duration::from_millis(200);

/// How often the tables are repeated while boxes are being sent.
pub const TABLE_INTERVAL: Duration = Duration::from_secs(10);

/// The detection-demand lease owner a ground station holds on a camera whose
/// boxes it wants over the radio. A drone sends boxes only under a live lease of
/// this owner: a ground station that reads the drone's detections over Wi-Fi
/// holds its lease under another name, so the same boxes never fly twice.
pub const GROUND_RADIO_OWNER: &str = "ground-radio";

const KIND_BOXES: u8 = 0;
const KIND_CLASS_NAMES: u8 = 1;
const KIND_SOURCE_NAMES: u8 = 2;

const SOURCE_ENTRY_CAMERA: u8 = 0;
const SOURCE_ENTRY_MODEL: u8 = 1;

/// The class index of a box whose label has no place in the table.
const CLASS_UNNAMED: u8 = u8::MAX;

/// One radio drone's batch, as the ground station's receive plane hands it to
/// the control plane over [`crate::paths::fleet_detections_sock`]: each frame is
/// a 4-byte big-endian length and one msgpack map of this. No frame is replayed
/// to a new client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotBatch {
    /// The fleet slot the drone transmits on.
    pub slot: u8,
    pub batch: DetectionBatch,
}

impl SlotBatch {
    pub fn to_msgpack(&self) -> Result<Vec<u8>, rmp_serde::encode::Error> {
        rmp_serde::to_vec_named(self)
    }

    /// Decode one frame body, refusing a batch version this build does not
    /// speak as [`DetectionBatch::from_msgpack`] does.
    pub fn from_msgpack(bytes: &[u8]) -> Result<Self, DetectionBatchError> {
        let decoded: Self = rmp_serde::from_slice(bytes)?;
        if decoded.batch.v != VISION_DETECTION_VERSION {
            return Err(DetectionBatchError::Version {
                got: decoded.batch.v,
                ours: VISION_DETECTION_VERSION,
            });
        }
        Ok(decoded)
    }
}

/// Why a datagram was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RadioDetectionsError {
    #[error("{0} bytes is shorter than the header")]
    TooShort(usize),
    #[error("unsupported version {0}")]
    Version(u8),
    #[error("unknown kind {0}")]
    Kind(u8),
    #[error("the body does not hold exactly {0} entries")]
    Length(u8),
    #[error("a name is not UTF-8")]
    Name,
}

/// The fixed header, field for field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    source: u8,
    count: u8,
    kind: u8,
    frame_time_ms: u32,
    sequence: u16,
    frame_width: u16,
    frame_height: u16,
    epoch: u16,
}

impl Header {
    /// The header of a table datagram; its count is patched in as entries are
    /// added.
    fn table(kind: u8, source: u8, epoch: u16) -> Self {
        Self {
            source,
            count: 0,
            kind,
            frame_time_ms: 0,
            sequence: 0,
            frame_width: 0,
            frame_height: 0,
            epoch,
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[DETECTIONS_RADIO_VERSION, self.source, self.count, self.kind]);
        out.extend_from_slice(&self.frame_time_ms.to_le_bytes());
        for v in [
            self.sequence,
            self.frame_width,
            self.frame_height,
            self.epoch,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }

    /// The header and the body behind it.
    fn read(payload: &[u8]) -> Result<(Self, &[u8]), RadioDetectionsError> {
        let Some((h, body)) = payload.split_first_chunk::<HEADER_LEN>() else {
            return Err(RadioDetectionsError::TooShort(payload.len()));
        };
        if h[0] != DETECTIONS_RADIO_VERSION {
            return Err(RadioDetectionsError::Version(h[0]));
        }
        let u16_at = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
        Ok((
            Self {
                source: h[1],
                count: h[2],
                kind: h[3],
                frame_time_ms: u32::from_le_bytes([h[4], h[5], h[6], h[7]]),
                sequence: u16_at(8),
                frame_width: u16_at(10),
                frame_height: u16_at(12),
                epoch: u16_at(14),
            },
            body,
        ))
    }
}

#[cfg(test)]
mod tests;
