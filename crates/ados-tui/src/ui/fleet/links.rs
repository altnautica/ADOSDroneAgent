//! The lines above the drones: the router, each hotspot and each radio group.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::model::fleet::{radio_label, Hotspot, RadioGroup, Router};
use crate::theme::Theme;

pub(super) fn opt<T>(v: Option<T>, text: impl Fn(T) -> String) -> String {
    v.map_or_else(|| "—".into(), text)
}

/// The router: its name, then what stands in its way, else this station's
/// address and the drones on each of its access points.
pub(super) fn router(t: &Theme, r: &Router) -> Line<'static> {
    let warn = Style::default().fg(t.warning());
    let mut spans = vec![Span::styled(format!("{:<10}", "Router"), t.accented())];
    if !r.ssid.is_empty() {
        spans.push(Span::styled(format!("  {}", r.ssid), t.text()));
    }
    if let Some(why) = &r.problem {
        spans.push(Span::styled(format!("  {why}"), warn));
        return Line::from(spans);
    }
    let addr = opt(r.addr.as_deref(), str::to_string);
    spans.push(Span::styled(format!("  {addr}"), t.text()));
    if !r.aps.is_empty() {
        spans.push(Span::styled("  drones per AP", t.dim()));
    }
    for ap in &r.aps {
        let text = format!("  {} {}", ap.label(), ap.drones);
        spans.push(Span::styled(text, t.text()));
        if ap.down > 0 {
            spans.push(Span::styled(" less quality", warn));
        }
    }
    Line::from(spans)
}

/// `  busy 31%`, coloured from the shares where the ground station starts to
/// step drones down.
fn busy(t: &Theme, pct: Option<f64>) -> [Span<'static>; 2] {
    let style = match pct {
        Some(p) if p > 70.0 => Style::default().fg(t.error()),
        Some(p) if p >= 50.0 => Style::default().fg(t.warning()),
        _ => t.text(),
    };
    [
        Span::styled("  busy ", t.dim()),
        Span::styled(format!("{:>4}", opt(pct, |p| format!("{p:.0}%"))), style),
    ]
}

pub(super) fn hotspot(t: &Theme, h: &Hotspot) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("{:<10}", format!("Hotspot {}", radio_label(&h.id))),
        t.accented(),
    )];
    spans.push(Span::styled(
        format!(
            "  ch {:<3} {:>3} MHz",
            opt(h.channel, |c| c.to_string()),
            opt(h.width_mhz, |w| w.to_string())
        ),
        t.text(),
    ));
    if h.up {
        spans.push(Span::styled(
            format!(
                "  {:>5} drones",
                format!(
                    "{}/{}",
                    opt(h.stations, |n| n.to_string()),
                    opt(h.max_stations, |n| n.to_string())
                )
            ),
            t.text(),
        ));
        spans.extend(busy(t, h.busy_pct));
    }
    match (&h.error, h.up) {
        (Some(e), true) => spans.push(Span::styled(
            format!("  {e}"),
            Style::default().fg(t.warning()),
        )),
        (e, false) => spans.push(Span::styled(
            format!("  down: {}", e.as_deref().unwrap_or("no reason reported")),
            Style::default().fg(t.error()),
        )),
        (None, true) => {}
    }
    Line::from(spans)
}

pub(super) fn radio_group(t: &Theme, g: &RadioGroup) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            format!("{:<10}", format!("RTL {}", radio_label(&g.id))),
            t.accented(),
        ),
        Span::styled(
            format!(
                "  ch {:<3}          {:>5} drones",
                opt(g.channel, |c| c.to_string()),
                opt(g.drones, |n| n.to_string())
            ),
            t.text(),
        ),
    ];
    spans.extend(busy(t, g.busy_pct));
    spans.push(Span::styled("  loss ", t.dim()));
    spans.push(Span::styled(
        opt(g.loss_pct, |p| format!("{p:.0}%")),
        t.text(),
    ));
    spans.push(Span::raw(" "));
    for a in &g.adapters {
        let (text, style) = if a.up {
            (format!(" {} {}", a.id, a.role), t.dim())
        } else {
            (format!(" {} down", a.id), Style::default().fg(t.error()))
        };
        spans.push(Span::styled(text, style));
    }
    Line::from(spans)
}
