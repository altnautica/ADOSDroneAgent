//! Rendering for the Fleet tab: the counts, one line per link, and the table.

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use super::links::{hotspot, opt, radio_group, router};
use super::FleetTab;
use crate::app::{Core, FrameOut, Hit};
use crate::model::fleet::{age, time_left, Bearer, Fleet, Member, Reserved};
use crate::poll::ResourceId;
use crate::ui::widgets::{rows, scroll_offset, truncate, truncate_line};

/// From this width the headings carry their units.
const WIDE: u16 = 116;
/// Rows the table keeps for its heading and drones, whatever is above it.
const MIN_TABLE: u16 = 7;

/// Which drone the ground station's own cockpit, controller and screen are on,
/// named here because its marked row may be scrolled away.
fn station_controls(core: &Core, fleet: &Fleet) -> Line<'static> {
    let t = &core.theme;
    let on = match &fleet.selected {
        Some(id) => Span::styled(
            format!("{} {}", core.sym.favourite, fleet.name_of(id)),
            t.accent_bold(),
        ),
        None => Span::styled("on no drone: c puts them on one", t.dim()),
    };
    Line::from(vec![Span::styled("Station controls  ", t.dim()), on])
}

/// A removed drone that did not confirm; the reason may be cut on a narrow
/// screen, so it comes last.
fn reserved(core: &Core, r: &Reserved) -> Line<'static> {
    let text = format!(
        "{} Slot {:02} reserved: {} removed, not confirmed (S frees it). {}",
        core.sym.warn, r.slot, r.name, r.reason
    );
    let style = Style::default().fg(core.theme.warning());
    Line::from(Span::styled(text, style))
}

pub(super) fn render(
    tab: &mut FleetTab,
    f: &mut Frame,
    area: Rect,
    core: &Core,
    out: &mut FrameOut,
) {
    let t = &core.theme;
    let old = tab.old(core);
    let Some(fleet) = &tab.fleet else {
        let text = old.unwrap_or_else(|| "Loading…".into());
        f.render_widget(Paragraph::new(Span::styled(text, t.dim())), area);
        return;
    };

    let mut top = Vec::new();
    if let Some(why) = &old {
        top.push(Line::from(Span::styled(
            format!("{} These readings are old: {why}", core.sym.warn),
            Style::default().fg(t.warning()),
        )));
    }
    if !fleet.members.is_empty() {
        top.push(station_controls(core, fleet));
    }
    top.extend(fleet.reserved.iter().map(|r| reserved(core, r)));
    top.extend(fleet.router.iter().map(|r| router(t, r)));
    top.extend(fleet.hotspots.iter().map(|h| hotspot(t, h)));
    if fleet.hotspots.is_empty() && fleet.router.is_none() {
        let none = "No hotspot or fleet router is set up";
        top.push(Line::from(Span::styled(none, t.dim())));
    }
    top.extend(fleet.radio_groups.iter().map(|g| radio_group(t, g)));
    let room = usize::from(area.height.saturating_sub(1 + MIN_TABLE)).max(1);
    if top.len() > room {
        let cut = top.len() - (room - 1);
        top.truncate(room - 1);
        top.push(Line::from(Span::styled(
            format!("+{cut} more lines: enlarge the terminal"),
            t.dim(),
        )));
    }

    // A tall terminal gets air between the three parts.
    let gap = u16::from(area.height >= 30);
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(gap),
        Constraint::Length(top.len() as u16),
        Constraint::Length(gap),
        Constraint::Min(0),
    ])
    .split(area);
    header(tab, fleet, f, parts[0], core);
    let width = usize::from(area.width);
    let top: Vec<Line> = top.into_iter().map(|l| truncate_line(l, width)).collect();
    f.render_widget(Paragraph::new(top), parts[2]);

    if fleet.members.is_empty() {
        let text = "No drones in this fleet yet. Press i to make a join file, copy it to the \
                    boot partition of each drone's card, and power the drone on.";
        f.render_widget(
            Paragraph::new(Span::styled(text, t.dim())).wrap(Wrap { trim: true }),
            parts[4],
        );
        return;
    }
    let selected = tab.selected_row().unwrap_or(0);
    let height = usize::from(parts[4].height.saturating_sub(1));
    // Never past the last page, so rows freed by a taller screen fill up.
    let last_page = fleet.members.len().saturating_sub(height);
    let offset = scroll_offset(selected, tab.offset.min(last_page), height);
    table(tab, fleet, f, parts[4], core, out, (selected, offset));
    tab.offset = offset;
}

fn header(tab: &FleetTab, fleet: &Fleet, f: &mut Frame, area: Rect, core: &Core) {
    let t = &core.theme;
    let s = &fleet.summary;
    let warn = |bad: bool| {
        if bad {
            Style::default().fg(t.warning())
        } else {
            t.bright()
        }
    };
    let counts = [
        ("Drones ", s.drones.to_string(), t.bright()),
        ("  Wi-Fi ", s.wifi.to_string(), t.bright()),
        ("  RTL ", s.rtl.to_string(), t.bright()),
        ("  offline ", s.offline.to_string(), warn(s.offline > 0)),
        (
            "  focus ",
            format!("{}/{}", s.focus_used, s.focus_max),
            t.bright(),
        ),
    ];
    let left: Vec<Span> = counts
        .into_iter()
        .flat_map(|(label, value, style)| {
            [Span::styled(label, t.dim()), Span::styled(value, style)]
        })
        .collect();
    f.render_widget(Paragraph::new(Line::from(left)), area);

    let invite = match (&tab.invite, core.slot(&ResourceId::FleetInvite)) {
        (Some(i), _) if i.active => {
            let left = i.expires_at.map(|at| {
                let now = tab.station_now_ms(core) / 1000;
                time_left(at.saturating_sub(now))
            });
            format!(
                "join file {}/{}, {} left",
                i.uses,
                i.max_uses,
                opt(left, |l| l)
            )
        }
        (Some(_), _) => "no join file: i".into(),
        (None, Some(slot)) if slot.error.is_some() => "join file —".into(),
        (None, _) => return,
    };
    f.render_widget(
        Paragraph::new(Span::styled(invite, t.dim())).alignment(Alignment::Right),
        area,
    );
}

/// One column: its heading and width on a narrow and on a wide screen, and
/// whether it is right-aligned.
struct Column {
    narrow: (&'static str, usize),
    wide: (&'static str, usize),
    right: bool,
}

const fn col(narrow: (&'static str, usize), wide: (&'static str, usize), right: bool) -> Column {
    Column {
        narrow,
        wide,
        right,
    }
}

/// The columns in order. The name takes what the others leave. A narrow
/// signal and speed are headed by their units, which are shorter.
const COLUMNS: [Column; 13] = [
    col(("#", 2), ("Slot", 4), true),
    col(("Name", 0), ("Name", 0), false),
    col(("Armed", 5), ("Armed", 5), false),
    col(("Batt", 4), ("Battery", 7), true),
    col(("Link", 7), ("Link", 10), false),
    col(("dBm", 4), ("Signal dBm", 10), true),
    col(("Mbps", 4), ("Speed Mbps", 10), true),
    col(("Loss", 4), ("Loss", 4), true),
    col(("Tier", 6), ("Tier", 11), false),
    col(("Video", 5), ("Video kbps", 10), true),
    col(("Boxes", 5), ("Boxes Hz", 8), true),
    col(("Seen", 4), ("Last seen", 9), true),
    // Whose focus it is: this page's own is marked.
    col(("", 1), ("", 1), false),
];
const NAME: usize = 1;
/// The longest a name column grows.
const NAME_MAX: usize = 40;

/// Each column's heading and width at this table width.
fn layout(width: u16) -> [(&'static str, usize); COLUMNS.len()] {
    let mut cols = COLUMNS.map(|c| if width >= WIDE { c.wide } else { c.narrow });
    // The cursor and the controls mark, and one space between columns.
    let fixed = 2 + cols.iter().map(|c| c.1).sum::<usize>() + COLUMNS.len() - 1;
    cols[NAME].1 = usize::from(width).saturating_sub(fixed).min(NAME_MAX);
    cols
}

fn cells(
    tab: &FleetTab,
    core: &Core,
    m: &Member,
    now_ms: u64,
    wide: bool,
) -> [(String, Style); COLUMNS.len()] {
    let t = &core.theme;
    let base = if m.bearer == Bearer::None {
        t.dim()
    } else {
        t.text()
    };
    let color = |c| Style::default().fg(c);
    let armed = match m.armed {
        Some(true) => ("ARMED".into(), color(t.error())),
        Some(false) => ("no".into(), base),
        None => ("—".into(), base),
    };
    let battery_style = match m.battery_pct {
        Some(p) if p <= 20.0 => color(t.error()),
        Some(p) if p <= 50.0 => color(t.warning()),
        _ => base,
    };
    let link_style = match m.bearer {
        Bearer::None => color(t.warning()),
        _ => base,
    };
    let loss_style = match m.retry_pct {
        Some(p) if p > 30.0 => color(t.error()),
        Some(p) if p > 10.0 => color(t.warning()),
        _ => base,
    };
    let pin = match (m.fixed_tier().is_some(), wide) {
        (false, _) => "",
        (true, true) => " fixed",
        (true, false) => "*",
    };
    let tier = opt(m.tier.as_deref(), |tier| format!("{tier}{pin}"));
    let tier_style = if m.focus { t.accent_bold() } else { base };
    let seen = opt(m.last_seen_ms, |ms| age(now_ms.saturating_sub(ms)));
    let held = if tab.focus.holds(&m.device_id) {
        core.sym.staged
    } else {
        ""
    };
    [
        (format!("{:02}", m.slot), base),
        (m.label(), base),
        armed,
        (opt(m.battery_pct, |v| format!("{v:.0}%")), battery_style),
        (m.link(), link_style),
        (opt(m.signal_dbm, |v| v.to_string()), base),
        (opt(m.rx_mbps, |v| format!("{v:.0}")), base),
        (opt(m.retry_pct, |v| format!("{v:.0}%")), loss_style),
        (tier, tier_style),
        (opt(m.video_kbps(), |v| format!("{v:.0}")), base),
        (opt(m.detections_hz, |v| format!("{v:.0}")), base),
        (seen, base),
        (held.to_string(), t.accented()),
    ]
}

fn pad(text: &str, width: usize, right: bool) -> String {
    let text = truncate(text, width);
    if right {
        format!("{text:>width$}")
    } else {
        format!("{text:<width$}")
    }
}

fn table(
    tab: &FleetTab,
    fleet: &Fleet,
    f: &mut Frame,
    area: Rect,
    core: &Core,
    out: &mut FrameOut,
    (selected, offset): (usize, usize),
) {
    let t = &core.theme;
    let cols = layout(area.width);
    // Two columns before the cells: the cursor, then whether the station's
    // controls are on this drone.
    let line = |cursor: &str, controls: &str, cells: [(String, Style); COLUMNS.len()]| {
        let mut spans = vec![
            Span::styled(cursor.to_string(), t.accented()),
            Span::styled(controls.to_string(), t.accent_bold()),
        ];
        for (i, (text, style)) in cells.into_iter().enumerate() {
            let sep = if i + 1 < COLUMNS.len() { " " } else { "" };
            let text = pad(&text, cols[i].1, COLUMNS[i].right);
            spans.push(Span::styled(format!("{text}{sep}"), style));
        }
        Line::from(spans)
    };
    let mut rects = rows(area);
    if let Some(rect) = rects.next() {
        let heads = cols.map(|(head, _)| (head.to_string(), t.dim()));
        f.render_widget(Paragraph::new(line(" ", " ", heads)), rect);
    }
    let now_ms = tab.station_now_ms(core);
    let wide = area.width >= WIDE;
    for ((i, m), rect) in fleet.members.iter().enumerate().skip(offset).zip(rects) {
        let mut cells = cells(tab, core, m, now_ms, wide);
        let controls = if fleet.selected.as_deref() == Some(&m.device_id) {
            core.sym.favourite
        } else {
            " "
        };
        let cursor = if i == selected {
            cells[0].1 = t.accent_bold();
            cells[NAME].1 = t.accent_bold();
            core.sym.row_marker
        } else {
            " "
        };
        f.render_widget(Paragraph::new(line(cursor, controls, cells)), rect);
        out.hit(rect, Hit::Row(i));
        out.row(m.device_id.clone(), rect);
    }
}

/// The line under the body for the selected drone: what stands in its way
/// first, then its readings with their units.
pub(super) fn detail(m: &Member) -> String {
    let name = m.label();
    if m.bearer == Bearer::None {
        return format!("{name}: not heard on Wi-Fi or RTL");
    }
    let number = |v: Option<f64>| opt(v, |v| format!("{v:.0}"));
    let mut out = format!(
        "{name}: {} · {} dBm · {} Mbps · {} kbps · frame {} ms old · boxes {} Hz{}",
        m.link(),
        opt(m.signal_dbm, |v| v.to_string()),
        number(m.rx_mbps),
        number(m.video_kbps()),
        opt(m.video.last_frame_age_ms, |v| v.to_string()),
        number(m.detections_hz),
        if m.tier_pinned { " · tier fixed" } else { "" }
    );
    if m.system_id_conflict {
        out.push_str(" · another drone uses its MAVLink id too");
    }
    out
}
