//! The Vehicle tab's trend charts: altitude and the battery's voltage, current
//! and remaining charge.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::Frame;

use crate::app::Core;

use super::chart::{line_chart, Trace};
use super::VehicleTab;

impl VehicleTab {
    pub(super) fn charts(&self, f: &mut Frame, area: Rect, core: &Core) {
        let t = &core.theme;
        let cols = Layout::horizontal([Constraint::Ratio(1, 4); 4]).split(area);
        let title = |name: &str, v: Option<f64>, unit: &str| match v {
            Some(v) => format!("{name} {v:.1} {unit}"),
            None => name.to_string(),
        };
        let h = &self.hist;
        let specs = [
            (title("Altitude", h.alt.last(), "m"), &h.alt, t.accent()),
            (title("Voltage", h.volts.last(), "V"), &h.volts, t.success()),
            (title("Current", h.amps.last(), "A"), &h.amps, t.warning()),
            (title("Remaining", h.pct.last(), "%"), &h.pct, t.info()),
        ];
        for ((name, ring, color), rect) in specs.into_iter().zip(cols.iter()) {
            line_chart(
                f,
                *rect,
                core,
                &name,
                "-2m",
                &[Trace {
                    name: "",
                    ring,
                    color,
                }],
            );
        }
    }
}
