//! The drone's half: batches into datagrams, and the tables their indexes need.

use super::{
    Header, BOX_LEN, CLASS_UNNAMED, HEADER_LEN, KIND_BOXES, KIND_CLASS_NAMES, KIND_SOURCE_NAMES,
    MAX_BOXES, SOURCE_ENTRY_CAMERA, SOURCE_ENTRY_MODEL,
};
use crate::aux_mux::AUX_MAX_PAYLOAD;
use crate::framebus::{BoundingBox, Detection, DetectionBatch, LockState, TrackState};

/// One camera and the model whose boxes on it are sent.
#[derive(Debug)]
struct Source {
    camera_id: String,
    model_id: String,
    sequence: u16,
}

/// Turns one drone's batches into radio datagrams.
///
/// Indexes are handed out as labels and cameras first appear and keep their
/// meaning for the whole epoch.
#[derive(Debug)]
pub struct RadioEncoder {
    epoch: u16,
    classes: Vec<String>,
    sources: Vec<Source>,
    tables_changed: bool,
}

impl RadioEncoder {
    /// An encoder with empty tables. `epoch` should differ from the one the
    /// previous process used, so take it from a random source.
    pub fn new(epoch: u16) -> Self {
        Self {
            epoch,
            classes: Vec::new(),
            sources: Vec::new(),
            tables_changed: false,
        }
    }

    /// Encode a whole-frame batch: its boxes, most confident first, at most
    /// [`MAX_BOXES`]. A detection without a box, or whose box lies outside the
    /// frame, is left out. `None` when the batch cannot be placed: the frame has
    /// no size, or every source index is taken.
    pub fn encode(&mut self, batch: &DetectionBatch) -> Option<Vec<u8>> {
        let frame_width = u16::try_from(batch.frame_width).ok().filter(|v| *v > 0)?;
        let frame_height = u16::try_from(batch.frame_height).ok().filter(|v| *v > 0)?;
        let source = self.source_index(&batch.camera_id, &batch.model_id)?;

        let mut boxes: Vec<([u16; 4], &Detection)> = batch
            .detections
            .iter()
            .filter_map(|d| Some((fractions(d.bbox?, frame_width, frame_height)?, d)))
            .collect();
        boxes.sort_by_key(|(_, d)| std::cmp::Reverse(confidence_byte(d.confidence)));
        boxes.truncate(MAX_BOXES);

        let sequence = {
            let s = &mut self.sources[usize::from(source)];
            s.sequence = s.sequence.wrapping_add(1);
            s.sequence
        };
        let mut out = Vec::with_capacity(HEADER_LEN + boxes.len() * BOX_LEN);
        Header {
            source,
            count: boxes.len() as u8,
            kind: KIND_BOXES,
            // The clock counts milliseconds since boot, so this wraps after 49
            // days of uptime.
            frame_time_ms: batch.ts_ms as u32,
            sequence,
            frame_width,
            frame_height,
            epoch: self.epoch,
        }
        .write(&mut out);
        for (rect, d) in boxes {
            for v in rect {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&track(d.track_id).to_le_bytes());
            let class = self.class_index(&d.class_label);
            out.extend_from_slice(&[class, confidence_byte(d.confidence), state_byte(d), 0]);
        }
        Some(out)
    }

    /// Whether an index was handed out since the last call: the tables should be
    /// sent before the boxes that use it.
    pub fn take_tables_changed(&mut self) -> bool {
        std::mem::take(&mut self.tables_changed)
    }

    /// Every table as datagrams, each within the aux payload limit.
    pub fn tables(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for (i, s) in self.sources.iter().enumerate() {
            write_table(
                &mut out,
                Header::table(KIND_SOURCE_NAMES, i as u8, self.epoch),
                [
                    (SOURCE_ENTRY_CAMERA, s.camera_id.as_str()),
                    (SOURCE_ENTRY_MODEL, s.model_id.as_str()),
                ],
            );
        }
        write_table(
            &mut out,
            Header::table(KIND_CLASS_NAMES, 0, self.epoch),
            self.classes
                .iter()
                .enumerate()
                .map(|(i, name)| (i as u8, name.as_str())),
        );
        out
    }

    fn source_index(&mut self, camera_id: &str, model_id: &str) -> Option<u8> {
        let at = self
            .sources
            .iter()
            .position(|s| s.camera_id == camera_id && s.model_id == model_id);
        if let Some(i) = at {
            return Some(i as u8);
        }
        let index = u8::try_from(self.sources.len()).ok()?;
        self.sources.push(Source {
            camera_id: camera_id.to_owned(),
            model_id: model_id.to_owned(),
            sequence: 0,
        });
        self.tables_changed = true;
        Some(index)
    }

    fn class_index(&mut self, label: &str) -> u8 {
        if let Some(i) = self.classes.iter().position(|c| c == label) {
            return i as u8;
        }
        if self.classes.len() >= usize::from(CLASS_UNNAMED) {
            return CLASS_UNNAMED;
        }
        self.classes.push(label.to_owned());
        self.tables_changed = true;
        (self.classes.len() - 1) as u8
    }
}

/// Append `entries` to `out` as table datagrams, starting another whenever the
/// next entry does not fit. No entries, no datagram.
fn write_table<'a>(
    out: &mut Vec<Vec<u8>>,
    header: Header,
    entries: impl IntoIterator<Item = (u8, &'a str)>,
) {
    let mut open: Option<Vec<u8>> = None;
    for (index, name) in entries {
        let name = fit(name);
        let needed = 2 + name.len();
        if open
            .as_ref()
            .is_some_and(|d| d.len() + needed > AUX_MAX_PAYLOAD)
        {
            out.extend(open.take());
        }
        let datagram = open.get_or_insert_with(|| {
            let mut d = Vec::with_capacity(AUX_MAX_PAYLOAD);
            header.write(&mut d);
            d
        });
        datagram.extend_from_slice(&[index, name.len() as u8]);
        datagram.extend_from_slice(name.as_bytes());
        // Byte 2 of the header is the entry count.
        datagram[2] += 1;
    }
    out.extend(open);
}

/// The longest prefix of `name` whose length fits one byte.
fn fit(name: &str) -> &str {
    let mut end = name.len().min(usize::from(u8::MAX));
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The box clipped to the frame, each side as a 16-bit fraction of it. `None`
/// when nothing of it is inside, or a side is not a number.
fn fractions(b: BoundingBox, width: u16, height: u16) -> Option<[u16; 4]> {
    if ![b.x, b.y, b.width, b.height].iter().all(|v| v.is_finite()) {
        return None;
    }
    let (fw, fh) = (f32::from(width), f32::from(height));
    let (x0, y0) = (b.x.max(0.0), b.y.max(0.0));
    let w = (b.x + b.width).min(fw) - x0;
    let h = (b.y + b.height).min(fh) - y0;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let frac = |v: f32, size: f32| (v / size * f32::from(u16::MAX)).round() as u16;
    Some([frac(x0, fw), frac(y0, fh), frac(w, fw), frac(h, fh)])
}

fn confidence_byte(confidence: f32) -> u8 {
    (confidence * 255.0).round() as u8
}

/// The track id as 32 bits, 0 when there is none. An id that does not fit is
/// sent as none: shortened, it could name another track.
fn track(id: Option<u64>) -> u32 {
    id.and_then(|id| u32::try_from(id).ok()).unwrap_or(0)
}

fn state_byte(d: &Detection) -> u8 {
    let track = match d.track_state {
        None => 0,
        Some(TrackState::Tentative) => 1,
        Some(TrackState::Confirmed) => 2,
        Some(TrackState::Lost) => 3,
    };
    let lock = match d.lock_state {
        None => 0,
        Some(LockState::Locked) => 1,
        Some(LockState::Uncertain) => 2,
        Some(LockState::Lost) => 3,
    };
    track | (lock << 2)
}
