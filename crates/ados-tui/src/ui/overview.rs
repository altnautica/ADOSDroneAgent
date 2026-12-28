//! Tab 1, Overview: the health verdict and the cockpit panels.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{Core, FrameOut, Tab};
use crate::keymap::{Command, Ctx};
use crate::model::autonomy::NAV_STATUS_PATH;
use crate::model::base_alerts::Level;
use crate::model::Health;
use crate::poll::{ResourceId, Sub};
use crate::ui::vehicle::VehicleTab;
use crate::ui::widgets::kv;

/// The Overview renders the global poll, and on a drone the flight-state
/// chip and alert count from its own copy of the Vehicle tab's readings.
#[derive(Default)]
pub struct OverviewTab {
    flight: VehicleTab,
}

impl Tab for OverviewTab {
    fn ctx(&self, _core: &Core) -> Vec<Ctx> {
        Vec::new()
    }

    fn subs(&self, core: &Core) -> Vec<Sub> {
        if core.profile() != "drone" {
            return Vec::new();
        }
        vec![
            Sub::every_ms(ResourceId::Telemetry, "/api/telemetry", 1000),
            Sub::every_ms(ResourceId::Battery, "/api/v1/battery", 2000),
            Sub::every_ms(ResourceId::NavStatus, NAV_STATUS_PATH, 1000),
        ]
    }

    /// Readings from before the Overview was last shown are not counted:
    /// the copy starts empty and fills from the reads that follow.
    fn on_activate(&mut self, _core: &mut Core) {
        self.flight = VehicleTab::default();
    }

    fn on_resource(&mut self, core: &mut Core, id: &ResourceId) {
        self.flight.on_resource(core, id);
    }

    fn on_command(&mut self, _core: &mut Core, _cmd: Command) -> bool {
        false
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, _out: &mut FrameOut) {
        let flight = if core.profile() == "drone" && core.dash().is_some() {
            self.flight.summary(core)
        } else {
            Vec::new()
        };
        let fleet = fleet_line(core);
        let fleet_rows = fleet.as_ref().map_or(0, |line| {
            // One row spare for the words that wrapping pushes down.
            let (w, width) = (line.width(), usize::from(area.width.max(1)));
            w.div_ceil(width) + usize::from(w > width)
        });
        let rows = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(flight.len() as u16),
            Constraint::Length(fleet_rows as u16),
            Constraint::Min(0),
        ])
        .split(area);
        verdict(f, rows[0], core);
        f.render_widget(Paragraph::new(flight), rows[1]);
        if let Some(line) = fleet {
            f.render_widget(Paragraph::new(line).wrap(Wrap { trim: false }), rows[2]);
        }
        let rows = [rows[0], rows[3]];
        match core.dash() {
            Some(d) => super::panels::body(f, rows[1], core, d),
            None => {
                let msg = match core.view.error.as_deref() {
                    Some(e) => why_text(core, e),
                    None => "Connecting to the agent…".into(),
                };
                f.render_widget(
                    Paragraph::new(msg)
                        .style(Style::default().fg(core.theme.warning()))
                        .wrap(Wrap { trim: false }),
                    rows[1],
                );
            }
        }
    }

    fn context_line(&self, core: &Core) -> Option<String> {
        core.dash().map(|d| d.status_summary())
    }
}

/// Where this drone stands with the ground station it joins; `None` when it
/// has neither a join file nor a fleet. Dim once the snapshot is old.
fn fleet_line(core: &Core) -> Option<Line<'static>> {
    let t = &core.theme;
    let join = core.dash()?.fleet_join.as_ref()?;
    let style = if core.stale() || core.view.error.is_some() {
        t.dim()
    } else {
        Style::default().fg(match join.level() {
            Some(Level::Critical | Level::Warning) => t.error(),
            Some(Level::Advisory) => t.warning(),
            None => t.success(),
        })
    };
    Some(kv(t, "Fleet", 9, Span::styled(join.text(), style)))
}

/// The one-word health verdict and its sub-line. A snapshot the agent is no
/// longer confirming never shows as a verdict: the failure takes the line, so
/// the last good snapshot cannot read as a live HEALTHY.
fn verdict(f: &mut Frame, area: Rect, core: &Core) {
    let t = &core.theme;
    let error = core.view.error.as_deref();
    let Some(d) = core.dash() else {
        let line = match error {
            Some(e) => Line::from(Span::styled(why_text(core, e), t.warning())),
            None => Line::from(Span::styled("· · ·", t.dim())),
        };
        f.render_widget(Paragraph::new(line), area);
        return;
    };
    let stale = core.stale();
    if error.is_some() || stale {
        let word = if core.view.locked() {
            "LOCKED"
        } else if error.is_some() {
            "UNREACHABLE"
        } else {
            "STALE"
        };
        let why = error.map_or_else(
            || "No answer from the agent.".to_string(),
            |e| why_text(core, e),
        );
        let line1 = Line::from(vec![
            Span::styled(
                format!("{} ", core.sym.warn),
                Style::default().fg(t.error()),
            ),
            Span::styled(
                word,
                Style::default().fg(t.error()).add_modifier(Modifier::BOLD),
            ),
        ]);
        let line2 = Line::from(Span::styled(
            format!("{why} · showing the last snapshot"),
            Style::default().fg(t.warning()),
        ));
        f.render_widget(Paragraph::new(vec![line1, line2]), area);
        return;
    }
    let health = d.health();
    let color = match health {
        Health::Healthy => t.success(),
        Health::Degraded | Health::Setup => t.warning(),
    };
    let word_style = match health {
        Health::Setup => Style::default().fg(color),
        _ => Style::default().fg(color).add_modifier(Modifier::BOLD),
    };
    let line1 = Line::from(vec![
        Span::styled(format!("{} ", health.dot()), Style::default().fg(color)),
        Span::styled(health.label(), word_style),
    ]);
    let summary = match d.health_cause() {
        Some(cause) => format!("{cause} · {}", d.status_summary()),
        None => d.status_summary(),
    };
    let line2 = Line::from(Span::styled(summary, t.dim()));
    f.render_widget(Paragraph::new(vec![line1, line2]), area);
}

/// The failed poll in words: a missing agent names the host and the retry key.
fn why_text(core: &Core, error: &str) -> String {
    if error == crate::poll::NO_AGENT {
        format!("{error} at {}. r retry", core.target.host)
    } else {
        error.to_string()
    }
}

#[cfg(test)]
mod fleet_line_tests {
    use std::time::Instant;

    use serde_json::{json, Value};

    use crate::app::App;
    use crate::model::ProfileRoutes;
    use crate::poll::PollResult;
    use crate::ui::tests::{draw, draw_buffer, test_app};

    /// A drone whose full status carries `join` as `fleetJoin`, when any.
    fn drone(join: Option<Value>) -> App {
        let mut full = json!({"services": [{"state": "active"}]});
        if let Some(join) = join {
            full["fleetJoin"] = join;
        }
        let result = PollResult {
            setup: Ok(json!({
                "version": "0.99.108", "device_name": "ados-x", "profile": "drone",
                "paired": true, "mavlink": {"connected": true}
            })),
            fc_status: None,
            status_full: Some(full),
            profile: ProfileRoutes::default(),
        };
        let mut app = test_app();
        app.core.now = Instant::now();
        let now = app.core.now;
        app.core.view.apply(result, now, "12:00:00".into());
        app
    }

    fn join(state: &str, reason: Option<&str>, slot: Option<u8>) -> Value {
        json!({"state": state, "reason": reason, "slot": slot,
               "gsDeviceId": "ground-0001", "ssid": "ADOS-GS-FIELD"})
    }

    /// The Overview at 80x24, with the words of the Fleet line on one line.
    fn shown(app: &mut App) -> String {
        let text = draw(app, 80, 24);
        let words = text.split(|c: char| c.is_whitespace() || c == '│');
        words
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn each_state_of_the_join_shows_what_the_operator_needs() {
        let cases = [
            (
                join(
                    "joining",
                    Some("Waiting for the hotspot ADOS-GS-FIELD."),
                    None,
                ),
                "Fleet joining ground-0001 · Waiting for the hotspot ADOS-GS-FIELD.",
            ),
            (
                join("joined", None, Some(3)),
                "Fleet joined ground-0001 · slot 3",
            ),
            (
                join(
                    "joined",
                    Some("Not on the hotspot ADOS-GS-FIELD now."),
                    Some(3),
                ),
                "Fleet joined ground-0001 · slot 3 · Not on the hotspot ADOS-GS-FIELD now.",
            ),
            (
                join("refused", Some("This join file has expired."), None),
                "Fleet refused · ground-0001 · This join file has expired.",
            ),
        ];
        for (status, want) in cases {
            let text = shown(&mut drone(Some(status)));
            assert!(text.contains(want), "missing {want:?}\n{text}");
        }
    }

    #[test]
    fn a_long_reason_is_shown_whole_on_a_small_screen() {
        let why = "The ground station's fleet is full: remove a drone there that no longer \
                   flies, or make room by joining this one to another ground station.";
        let text = shown(&mut drone(Some(join("refused", Some(why), None))));
        assert!(text.contains(why), "{text}");
    }

    #[test]
    fn a_join_file_that_cannot_be_read_names_no_ground_station() {
        let status = json!({"state": "refused", "reason": "The join file is not valid.",
                            "slot": null, "gsDeviceId": null, "ssid": null});
        let text = shown(&mut drone(Some(status)));
        assert!(
            text.contains("Fleet refused · The join file is not valid."),
            "{text}"
        );
    }

    #[test]
    fn a_drone_with_no_join_file_and_no_fleet_shows_no_fleet_line() {
        let text = draw(&mut drone(None), 80, 24);
        assert!(!text.contains("Fleet"), "{text}");
    }

    #[test]
    fn a_refusal_stands_out_and_an_old_one_does_not() {
        use crate::theme::{Theme, ThemeId, Tier};
        let style_of = |app: &mut App| {
            let buf = draw_buffer(app, 80, 24);
            let row = (0..24)
                .find(|y| (1..6).map(|x| buf[(x, *y)].symbol()).collect::<String>() == "Fleet")
                .expect("the Fleet line");
            buf[(11, row)].fg
        };
        let mut app = drone(Some(join("refused", Some("Full."), None)));
        // Whatever the terminal running the tests says about colour.
        app.core.theme = Theme::new(Tier::Truecolor, ThemeId::Amber, false);
        assert_eq!(style_of(&mut app), app.core.theme.error());
        app.core.view.error = Some("no answer".into());
        assert_ne!(style_of(&mut app), app.core.theme.error());
    }
}
