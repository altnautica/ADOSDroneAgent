//! Tab 3, Link: the WFB radio card and 5-minute trends, the LoRa lane, and
//! the ground station's adapters, receiver and mesh.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::Value;

use crate::app::{Core, FrameOut, Tab};
use crate::keymap::{Command, Ctx};
use crate::model::base_alerts::Level;
use crate::model::link::{
    feed_adapters, feed_combined, feed_lora, feed_relays, Counters, LinkHistory, Wfb,
};
use crate::model::spec_text::spec_text;
use crate::poll::{ResourceId, Sub};

mod radio;
mod tables;

#[derive(Default)]
pub struct LinkTab {
    wfb: Option<Wfb>,
    hist: LinkHistory,
    counters: Counters,
}

pub(super) fn or_dash<T>(v: Option<T>, f: impl Fn(T) -> String) -> String {
    v.map(f).unwrap_or_else(|| "—".into())
}

impl LinkTab {
    fn ground(core: &Core) -> bool {
        core.profile() == "ground_station"
    }
}

impl Tab for LinkTab {
    fn ctx(&self, _core: &Core) -> Vec<Ctx> {
        Vec::new()
    }

    fn subs(&self, core: &Core) -> Vec<Sub> {
        let mut subs = vec![
            Sub::every_ms(ResourceId::Wfb, "/api/wfb", 2000),
            Sub::every_ms(ResourceId::Lora, "/api/v1/lora", 2000),
            Sub::every_ms(ResourceId::LoraBeacons, "/api/v1/lora/beacons", 5000),
        ];
        if Self::ground(core) {
            subs.push(Sub::every_ms(
                ResourceId::Mesh,
                "/api/v1/ground-station/mesh",
                2000,
            ));
            subs.push(Sub::every_ms(
                ResourceId::ReceiverCombined,
                "/api/v1/ground-station/wfb/receiver/combined",
                2000,
            ));
            subs.push(Sub::every_ms(
                ResourceId::ReceiverRelays,
                "/api/v1/ground-station/wfb/receiver/relays",
                2000,
            ));
            subs.push(Sub::every_ms(
                ResourceId::VideoConfig,
                "/api/video/config",
                5000,
            ));
            subs.push(Sub::every_ms(ResourceId::VideoStatus, "/api/video", 2000));
            subs.push(Sub::every_ms(
                ResourceId::VideoLatency,
                "/api/video/latency",
                2000,
            ));
        }
        subs
    }

    fn on_deactivate(&mut self, _core: &mut Core) {
        // Polling stops while the tab is hidden; a baseline kept across the gap
        // would make the first delta after returning cover the whole absence.
        self.counters = Counters::default();
    }

    fn on_resource(&mut self, core: &mut Core, id: &ResourceId) {
        let Some(v) = core
            .slot(id)
            .filter(|s| s.error.is_none())
            .and_then(|s| s.value.as_ref())
        else {
            return;
        };
        match id {
            ResourceId::Wfb => {
                let w = Wfb::from_value(v);
                self.hist.record(&w);
                feed_adapters(&mut self.counters, v);
                self.wfb = Some(w);
            }
            ResourceId::Lora => feed_lora(&mut self.counters, v),
            ResourceId::ReceiverCombined => feed_combined(&mut self.counters, v),
            ResourceId::ReceiverRelays => feed_relays(&mut self.counters, v),
            _ => {}
        }
    }

    fn on_command(&mut self, _core: &mut Core, _cmd: Command) -> bool {
        false
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, _out: &mut FrameOut) {
        let lora_present = core
            .value(&ResourceId::Lora)
            .and_then(|v| v.get("present"))
            .and_then(Value::as_bool)
            == Some(true);
        let ground = Self::ground(core);
        // A ground station re-pairing its mis-keyed drone says so across the
        // whole tab, above the card whose diagnosis it explains; so does a
        // drone whose delivered fleet slot waits for landing, or whose radio
        // failed to restart onto it.
        let notice = if self.wfb.as_ref().is_some_and(|w| w.repairing) {
            Some((spec_text("alert.gs_repairing", &[]), core.theme.warning()))
        } else {
            core.dash()
                .filter(|_| !ground)
                .and_then(|d| d.fleet_apply.as_ref())
                .and_then(|f| f.alert())
                .map(|a| {
                    let color = if a.level == Level::Warning {
                        core.theme.error()
                    } else {
                        core.theme.warning()
                    };
                    (a.title, color)
                })
        };
        let mut constraints = Vec::new();
        if notice.is_some() {
            constraints.push(Constraint::Length(1));
        }
        constraints.push(Constraint::Length(12));
        if ground {
            constraints.push(Constraint::Min(8));
        }
        if lora_present {
            constraints.push(Constraint::Min(7));
        }
        constraints.push(Constraint::Length(0));
        let rows = Layout::vertical(constraints).split(area);
        let mut next = 0;
        if let Some((text, color)) = notice {
            let line = Line::from(Span::styled(text, Style::default().fg(color)));
            f.render_widget(Paragraph::new(line), rows[next]);
            next += 1;
        }
        let top =
            Layout::horizontal([Constraint::Length(50), Constraint::Min(30)]).split(rows[next]);
        self.card(f, top[0], core);
        self.trends(f, top[1], core);
        next += 1;
        if ground {
            tables::ground(f, rows[next], core, &self.counters);
            next += 1;
        }
        if lora_present {
            tables::lora(f, rows[next], core, &self.counters);
        }
    }

    fn context_line(&self, core: &Core) -> Option<String> {
        let mut s =
            "FEC and loss are per 1 s radio interval · trends: last 5 min at 2 s".to_string();
        if Self::ground(core) {
            s.push_str(" · Δ = change since the last 2 s poll");
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests;
