//! The ground station's half: one drone's datagrams back into whole batches.

use std::collections::BTreeMap;

use super::{
    Header, RadioDetectionsError, BOX_LEN, KIND_BOXES, KIND_CLASS_NAMES, KIND_SOURCE_NAMES,
    SOURCE_ENTRY_CAMERA, SOURCE_ENTRY_MODEL,
};
use crate::framebus::{
    BoundingBox, Detection, DetectionBatch, LockState, TrackState, VISION_DETECTION_VERSION,
};

/// How far behind the newest sequence a datagram may be and still count as
/// reordered. Anything further back is taken as new: the drone sent on while
/// this end heard nothing for a long time.
const REORDER_WINDOW: u16 = 64;

/// What is known of one source.
#[derive(Debug, Default)]
struct Source {
    camera_id: Option<String>,
    model_id: Option<String>,
    newest: Option<u16>,
}

/// Rebuilds one drone's batches, holding the tables it has sent.
#[derive(Debug, Default)]
pub struct RadioDecoder {
    epoch: Option<u16>,
    classes: BTreeMap<u8, String>,
    sources: BTreeMap<u8, Source>,
}

impl RadioDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take one datagram. A boxes datagram returns its batch, unless a newer one
    /// of the same source was already returned; a table is kept and returns
    /// nothing. A refused datagram changes nothing.
    ///
    /// Until its table has arrived, a class or a camera is named by its index
    /// and the model is the empty string. The batch's `frame_id` is the radio
    /// sequence, and what the radio does not carry (masks, keypoints, depth,
    /// association confidence) is absent.
    pub fn accept(
        &mut self,
        payload: &[u8],
    ) -> Result<Option<DetectionBatch>, RadioDetectionsError> {
        let (header, body) = Header::read(payload)?;
        match header.kind {
            KIND_BOXES => {
                let (boxes, rest) = body.as_chunks::<BOX_LEN>();
                if boxes.len() != usize::from(header.count) || !rest.is_empty() {
                    return Err(RadioDetectionsError::Length(header.count));
                }
                self.enter(header.epoch);
                Ok(self.batch(&header, boxes))
            }
            KIND_CLASS_NAMES => {
                let entries = read_entries(header.count, body)?;
                self.enter(header.epoch);
                for (index, name) in entries {
                    self.classes.insert(index, name.to_owned());
                }
                Ok(None)
            }
            KIND_SOURCE_NAMES => {
                let entries = read_entries(header.count, body)?;
                self.enter(header.epoch);
                let source = self.sources.entry(header.source).or_default();
                for (index, name) in entries {
                    match index {
                        SOURCE_ENTRY_CAMERA => source.camera_id = Some(name.to_owned()),
                        SOURCE_ENTRY_MODEL => source.model_id = Some(name.to_owned()),
                        _ => {}
                    }
                }
                Ok(None)
            }
            other => Err(RadioDetectionsError::Kind(other)),
        }
    }

    /// Drop every table when the drone has started its own over.
    fn enter(&mut self, epoch: u16) {
        if self.epoch != Some(epoch) {
            *self = Self {
                epoch: Some(epoch),
                ..Self::default()
            };
        }
    }

    fn batch(&mut self, h: &Header, boxes: &[[u8; BOX_LEN]]) -> Option<DetectionBatch> {
        let source = self.sources.entry(h.source).or_default();
        if source
            .newest
            .is_some_and(|newest| newest.wrapping_sub(h.sequence) < REORDER_WINDOW)
        {
            return None;
        }
        source.newest = Some(h.sequence);
        let camera_id = source
            .camera_id
            .clone()
            .unwrap_or_else(|| h.source.to_string());
        let model_id = source.model_id.clone().unwrap_or_default();
        Some(DetectionBatch {
            v: VISION_DETECTION_VERSION,
            model_id,
            camera_id,
            frame_id: u64::from(h.sequence),
            ts_ms: i64::from(h.frame_time_ms),
            ts_sensor_ms: None,
            camera_pose: None,
            frame_width: u32::from(h.frame_width),
            frame_height: u32::from(h.frame_height),
            crop_window: None,
            detections: boxes.iter().map(|b| self.detection(h, b)).collect(),
        })
    }

    fn detection(&self, h: &Header, b: &[u8; BOX_LEN]) -> Detection {
        let side = |i: usize, size: u16| {
            f32::from(u16::from_le_bytes([b[i], b[i + 1]])) / f32::from(u16::MAX) * f32::from(size)
        };
        let track = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
        let (class, confidence, state) = (b[12], b[13], b[14]);
        Detection {
            bbox: Some(BoundingBox {
                x: side(0, h.frame_width),
                y: side(2, h.frame_height),
                width: side(4, h.frame_width),
                height: side(6, h.frame_height),
            }),
            class_label: self
                .classes
                .get(&class)
                .cloned()
                .unwrap_or_else(|| class.to_string()),
            confidence: f32::from(confidence) / 255.0,
            track_id: (track != 0).then_some(u64::from(track)),
            assoc_confidence: None,
            lock_state: match (state >> 2) & 0b11 {
                1 => Some(LockState::Locked),
                2 => Some(LockState::Uncertain),
                3 => Some(LockState::Lost),
                _ => None,
            },
            attributes: None,
            mask: None,
            keypoints: None,
            depth: None,
            world_pos: None,
            track_state: match state & 0b11 {
                1 => Some(TrackState::Tentative),
                2 => Some(TrackState::Confirmed),
                3 => Some(TrackState::Lost),
                _ => None,
            },
            appearance_id: None,
        }
    }
}

/// The `count` entries that make up exactly `body`.
fn read_entries(count: u8, mut body: &[u8]) -> Result<Vec<(u8, &str)>, RadioDetectionsError> {
    let short = RadioDetectionsError::Length(count);
    let mut entries = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let [index, len, rest @ ..] = body else {
            return Err(short);
        };
        let (name, rest) = rest.split_at_checked(usize::from(*len)).ok_or(short)?;
        let name = std::str::from_utf8(name).map_err(|_| RadioDetectionsError::Name)?;
        entries.push((*index, name));
        body = rest;
    }
    if !body.is_empty() {
        return Err(short);
    }
    Ok(entries)
}
