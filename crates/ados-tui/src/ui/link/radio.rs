//! The WFB radio card and its 5-minute trends.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::Value;

use super::{or_dash, LinkTab};
use crate::app::Core;
use crate::model::link::Wfb;
use crate::poll::ResourceId;
use crate::ui::vehicle::chart::{line_chart, Trace};
use crate::ui::widgets::{chip, kv, kv_text, panel, render_cells, Cell};

/// The regulatory domain as the one name every surface uses: the raw
/// `global` token is the "Unrestricted" setting.
fn region_label(domain: Option<&str>) -> String {
    match domain {
        None => "—".into(),
        Some(d) if d.eq_ignore_ascii_case("global") => "Unrestricted".into(),
        Some(d) => d.to_string(),
    }
}

/// The radio path on one line: the kernel driver, or the userspace driver with
/// its version and last retune time. `None` before the radio reports it.
pub(super) fn radio_path(w: &Wfb) -> Option<String> {
    match w.backend.as_deref()? {
        "userspace" => {
            let mut s = "userspace driver".to_string();
            if let Some(v) = &w.radiod_version {
                s.push_str(&format!(" {v}"));
            }
            if let Some(us) = w.hop_us_last {
                s.push_str(&format!(" · retune {:.1} ms", us as f64 / 1000.0));
            }
            Some(s)
        }
        other => Some(format!("{other} driver")),
    }
}

/// The ground station's received video on one line: stream state, codec,
/// viewers and the SEI glass-to-glass latency, from `GET /api/video` and
/// `GET /api/video/latency`. A reading the agent does not give is a dash.
fn video_receive_line(status: Option<&Value>, latency: Option<&Value>) -> String {
    let Some(v) = status else {
        return "—".into();
    };
    let mtx = v.get("mediamtx");
    let running = mtx.and_then(|m| m.get("running")).and_then(Value::as_bool);
    let ready = mtx.and_then(|m| m.get("ready")).and_then(Value::as_bool) == Some(true);
    let state = if running == Some(false) {
        "media server down"
    } else if v.get("state").and_then(Value::as_str) == Some("running") && ready {
        "receiving"
    } else {
        "no stream"
    };
    let tracks = mtx
        .and_then(|m| m.get("tracks"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_else(|| "—".into());
    let viewers = mtx
        .and_then(|m| m.get("readers"))
        .and_then(Value::as_u64)
        .map_or_else(|| "—".into(), |n| n.to_string());
    let lat = latency
        .and_then(|l| l.get("latency_ms"))
        .and_then(Value::as_f64)
        .map_or_else(|| "—".into(), |ms| format!("{ms:.0} ms"));
    format!("{state} · {tracks} · {viewers} viewers · {lat}")
}

fn state_color(core: &Core, state: &str) -> Color {
    let t = &core.theme;
    match state {
        "connected" | "active" => t.success(),
        "degraded" | "searching" | "connecting" | "binding" | "auto_pairing" | "rf_unverified" => {
            t.warning()
        }
        "stale" | "disabled" | "unknown" => t.muted(),
        _ => t.error(),
    }
}

/// The ground station's link key state from `GET /api/video/config` →
/// `hopping.key_status`, as operator copy and whether it warns. `None` when
/// the field is absent (drone side, older agent, no beacon heard yet) or
/// carries an unknown value.
pub(super) fn key_status_view(cfg: &Value) -> Option<(&'static str, bool)> {
    match cfg.get("hopping")?.get("key_status")?.as_str()? {
        "bound" => Some(("bound", false)),
        "cold_start" => Some(("waiting for key (cold start)", true)),
        "key_unavailable" => Some(("key unavailable", true)),
        _ => None,
    }
}

impl LinkTab {
    pub(super) fn card(&self, f: &mut Frame, area: Rect, core: &Core) {
        let t = &core.theme;
        let block = panel(t, core.sym, "WFB radio");
        let inner = block.inner(area);
        f.render_widget(block, area);
        let Some(w) = &self.wfb else {
            let msg = core
                .slot(&ResourceId::Wfb)
                .and_then(|s| s.error.clone())
                .unwrap_or_else(|| "Loading…".into());
            f.render_widget(Paragraph::new(Span::styled(msg, t.dim())), inner);
            return;
        };
        const W: usize = 9;
        let mut state = vec![
            Span::styled(format!("{:<W$} ", "State"), t.dim()),
            chip(
                t,
                &w.state.replace('_', " ").to_uppercase(),
                state_color(core, &w.state),
            ),
        ];
        if let Some(d) = &w.link_diag {
            state.push(Span::styled(format!(" {d}"), t.dim()));
        }
        let mut lines = vec![Line::from(state)];
        let adapter = [w.interface.clone(), w.chipset.clone(), w.driver.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(kv_text(
            t,
            "Adapter",
            W,
            if adapter.is_empty() {
                "no adapter".into()
            } else {
                adapter
            },
        ));
        if let Some(path) = radio_path(w) {
            lines.push(kv_text(t, "Path", W, path));
        }
        let actual = match (w.actual_channel, w.channel) {
            (Some(a), Some(c)) if a != c => format!(" (home {c})"),
            _ => String::new(),
        };
        lines.push(kv_text(
            t,
            "Channel",
            W,
            format!(
                "{}{actual} · {} · {}",
                or_dash(w.actual_channel.or(w.channel), |c| c.to_string()),
                or_dash(w.frequency_mhz, |f| format!("{f} MHz")),
                or_dash(w.bandwidth_mhz, |b| format!("{b} MHz wide"))
            ),
        ));
        lines.push(kv_text(
            t,
            "MCS / TX",
            W,
            format!(
                "MCS {} · {} of {} dBm",
                or_dash(w.mcs_index, |m| m.to_string()),
                or_dash(w.tx_power_dbm, |p| format!("{p:.0}")),
                or_dash(w.tx_power_max_dbm, |p| format!("{p:.0}"))
            ),
        ));
        lines.push(kv_text(
            t,
            "Region",
            W,
            region_label(w.regulatory_domain.as_deref()),
        ));
        lines.push(kv_text(
            t,
            "Signal",
            W,
            format!(
                "RSSI {} · SNR {} · noise {}",
                or_dash(w.rssi_dbm, |v| format!("{v:.0} dBm")),
                or_dash(w.snr_db, |v| format!("{v:.0} dB")),
                or_dash(w.noise_dbm, |v| format!("{v:.0}"))
            ),
        ));
        lines.push(kv_text(
            t,
            "Traffic",
            W,
            format!(
                "loss {} · {}",
                or_dash(w.loss_percent, |v| format!("{v:.1} %")),
                or_dash(w.bitrate_kbps, |v| format!("{:.2} Mbit/s", v / 1000.0))
            ),
        ));
        let fec_failed_style = match w.fec_failed {
            Some(n) if n > 0 => Style::default().fg(t.warning()),
            _ => t.bright(),
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{:<W$} ", "FEC"), t.dim()),
            Span::styled(
                format!("recovered {}", or_dash(w.fec_recovered, |n| n.to_string())),
                t.bright(),
            ),
            Span::styled(" · ", t.dim()),
            Span::styled(
                format!("failed {}", or_dash(w.fec_failed, |n| n.to_string())),
                fec_failed_style,
            ),
            Span::styled(" per 1 s", t.dim()),
        ]));
        if let Some(r) = w.restart_count.filter(|_| !w.ground) {
            lines.push(kv(
                t,
                "Restarts",
                W,
                Span::styled(
                    r.to_string(),
                    if r > 0 {
                        Style::default().fg(t.warning())
                    } else {
                        t.bright()
                    },
                ),
            ));
        }
        if let Some((label, warn)) = core
            .value(&ResourceId::VideoConfig)
            .and_then(key_status_view)
        {
            // `bound` is neutral: it says this station's key reads, not that
            // the pair is keyed alike.
            let style = if warn {
                Style::default().fg(t.warning())
            } else {
                t.bright()
            };
            lines.push(kv(t, "Link key", W, Span::styled(label, style)));
        }
        if w.ground {
            lines.push(kv_text(
                t,
                "Video",
                W,
                video_receive_line(
                    core.value(&ResourceId::VideoStatus),
                    core.value(&ResourceId::VideoLatency),
                ),
            ));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    pub(super) fn trends(&self, f: &mut Frame, area: Rect, core: &Core) {
        let t = &core.theme;
        let rows = Layout::vertical([
            Constraint::Min(5),
            Constraint::Length(3),
            Constraint::Length(3),
        ])
        .split(area);
        line_chart(
            f,
            rows[0],
            core,
            "RSSI dBm · SNR dB",
            "-5m",
            &[
                Trace {
                    name: "RSSI",
                    ring: &self.hist.rssi,
                    color: t.accent(),
                },
                Trace {
                    name: "SNR",
                    ring: &self.hist.snr,
                    color: t.info(),
                },
            ],
        );
        let spark = |f: &mut Frame, rect: Rect, title: String, data: Vec<u64>, color: Color| {
            let block = panel(t, core.sym, &title);
            let inner = block.inner(rect);
            f.render_widget(block, rect);
            render_cells(
                f,
                t,
                inner,
                vec![Cell::Spark {
                    data,
                    max: None,
                    color,
                }],
            );
        };
        spark(
            f,
            rows[1],
            format!(
                "Loss {}",
                or_dash(self.hist.loss.last(), |v| format!("{v:.1} %"))
            ),
            self.hist.loss.spark(10.0),
            t.warning(),
        );
        spark(
            f,
            rows[2],
            format!(
                "Bitrate {}",
                or_dash(self.hist.bitrate.last(), |v| format!(
                    "{:.2} Mbit/s",
                    v / 1000.0
                ))
            ),
            self.hist.bitrate.spark(1.0),
            t.success(),
        );
    }
}

#[cfg(test)]
mod receive_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn region_global_reads_unrestricted() {
        assert_eq!(region_label(Some("global")), "Unrestricted");
        assert_eq!(region_label(Some("US")), "US");
        assert_eq!(region_label(None), "—");
    }

    #[test]
    fn the_received_video_reads_on_one_line() {
        let status = json!({"state": "running", "mediamtx": {"running": true, "ready": true,
                            "tracks": ["H264"], "readers": 2}});
        let latency = json!({"latency_ms": 142.4});
        assert_eq!(
            video_receive_line(Some(&status), Some(&latency)),
            "receiving · H264 · 2 viewers · 142 ms"
        );
        let idle = json!({"state": "not_initialized", "mediamtx": {"running": true}});
        assert_eq!(
            video_receive_line(Some(&idle), None),
            "no stream · — · — viewers · —"
        );
        assert_eq!(video_receive_line(None, None), "—");
    }
}
