//! The part of the scene one update's detections cover.

use ados_protocol::framebus::BoundingBox;

use super::kalman::Box4;

/// What a detector looked at when it did not look at the whole frame: a
/// window, and the one class it searched for there. A track the search could
/// not have found is not missed by it.
#[derive(Debug, Clone, Copy)]
pub struct SearchArea<'a> {
    /// The window, in the detections' pixels. A box cut by its edge counts as
    /// not looked at, so a side that is the frame's own edge should reach past
    /// it.
    pub window: BoundingBox,
    /// The class searched for; `None` for every class.
    pub class_label: Option<&'a str>,
}

impl SearchArea<'_> {
    /// Whether the search would have found an object of `class` at `b`.
    pub(super) fn covers(&self, b: &Box4, class: &str) -> bool {
        let w = &self.window;
        self.class_label.is_none_or(|c| c == class)
            && b.x1 >= w.x
            && b.y1 >= w.y
            && b.x2 <= w.x + w.width
            && b.y2 <= w.y + w.height
    }
}
