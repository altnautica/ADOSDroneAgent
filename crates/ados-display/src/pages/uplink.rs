//! Uplink detail page.
//!
//! The drilldown from the dashboard's uplink/remote tile. It shows the remote
//! reach across the top band (Tailscale state, the node's tailnet name,
//! address and HTTPS address, and whether Mission Control has paired), and a
//! cellular band (signal bars, RSRP/RSRQ/SINR, band, IP, tech) below — or,
//! with no modem, the uplink the agent reports (Ethernet, WiFi client, none,
//! or unknown).
//!
//! Remote state comes from [`PageContext::remote`], the modem from
//! [`PageContext::uplink`], and the uplink kind from [`PageContext::network`].

use crate::graphics::fonts::{FontFace, LoadedFont};
use crate::graphics::palette::Palette;
use crate::graphics::primitives::{fill_circle, fill_rect_outline, text, Canvas};
use crate::pages::{
    blank_panel, Chrome, HitAction, HitZone, NetworkCtx, Page, PageContext, RemoteCtx,
    TailscaleReach, UplinkCtx,
};
use crate::widgets::{draw_detail_header, DETAIL_HEADER_H};

/// Header band height shared by every detail modal.
const HEADER_H: i32 = DETAIL_HEADER_H;

const REMOTE_BAND_Y: i32 = HEADER_H + 4;
const REMOTE_BAND_H: i32 = 86;
const CELL_BAND_Y: i32 = REMOTE_BAND_Y + REMOTE_BAND_H + 4;

/// The badge severity that maps a remote state to a color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Severity {
    Ok,
    Warn,
    Muted,
}

/// Map a measured RSRP to a 0..=4 signal-bar count.
fn bars_for_rsrp(rsrp_dbm: Option<f64>) -> i32 {
    match rsrp_dbm {
        None => 0,
        Some(v) if v >= -90.0 => 4,
        Some(v) if v >= -100.0 => 3,
        Some(v) if v >= -110.0 => 2,
        Some(_) => 1,
    }
}

/// The remote badge label + severity from the Tailscale state.
fn remote_state_label(remote: &RemoteCtx) -> (&'static str, Severity) {
    match remote.tailscale {
        TailscaleReach::Running => ("TAILSCALE UP", Severity::Ok),
        TailscaleReach::WaitingApproval => ("AWAITING APPROVAL", Severity::Warn),
        TailscaleReach::NeedsLogin => ("TAILSCALE DOWN", Severity::Warn),
        TailscaleReach::Absent => ("ON MY NETWORK", Severity::Muted),
        TailscaleReach::Unknown => ("REMOTE —", Severity::Muted),
    }
}

/// The uplink detail view, registered as `details.uplink`.
pub struct UplinkDetailPage;

impl Page for UplinkDetailPage {
    fn id(&self) -> &'static str {
        "details.uplink"
    }

    fn chrome(&self) -> Chrome {
        Chrome::FullScreen
    }

    fn refresh_hz(&self) -> f32 {
        2.0
    }

    fn render(&self, ctx: &PageContext, palette: &Palette) -> Canvas {
        let mut canvas = blank_panel(palette);
        draw_detail_header(&mut canvas, palette, "Uplink");

        render_remote_band(&mut canvas, palette, &ctx.remote);
        if ctx.uplink.modem_present {
            render_cellular_band(&mut canvas, palette, &ctx.uplink);
        } else {
            render_wifi_fallback(&mut canvas, palette, &ctx.network, &ctx.uplink);
        }
        canvas
    }

    fn hit_zones(&self, _ctx: &PageContext) -> Vec<HitZone> {
        vec![HitZone::new(8, 8, 40, 32, HitAction::Back)]
    }
}

/// Paint the top remote band: status badge + tailnet name/address/HTTPS URL,
/// and the Mission Control pair state.
fn render_remote_band(canvas: &mut Canvas, palette: &Palette, remote: &RemoteCtx) {
    let (label, severity) = remote_state_label(remote);
    let color = match severity {
        Severity::Ok => palette.status_success,
        Severity::Warn => palette.status_warning,
        Severity::Muted => palette.text_tertiary,
    };

    // Status dot (10 px disc centered at (17, REMOTE_BAND_Y + 11)).
    fill_circle(canvas, 17, REMOTE_BAND_Y + 11, 5, color, None);
    let title_font = LoadedFont::new(FontFace::SansBold, 14);
    text(
        canvas,
        &title_font,
        label,
        28,
        REMOTE_BAND_Y + 4,
        palette.text_primary,
    );

    let body_font = LoadedFont::new(FontFace::MonoRegular, 11);
    let dash = || "--".to_string();
    let name = remote
        .tailscale_short_name()
        .map(str::to_string)
        .unwrap_or_else(dash);
    let ip = remote.tailscale_ip.clone().unwrap_or_else(dash);
    let url = remote
        .tailscale_url
        .as_deref()
        .map(|u| u.trim_start_matches("https://").to_string())
        .unwrap_or_else(|| "off".to_string());
    text(
        canvas,
        &body_font,
        &format!("name  {name}"),
        12,
        REMOTE_BAND_Y + 28,
        palette.text_secondary,
    );
    text(
        canvas,
        &body_font,
        &format!("ip    {ip}"),
        12,
        REMOTE_BAND_Y + 44,
        palette.text_secondary,
    );
    text(
        canvas,
        &body_font,
        &format!("https {url}"),
        12,
        REMOTE_BAND_Y + 60,
        palette.text_secondary,
    );

    let pair_font = LoadedFont::new(FontFace::MonoBold, 12);
    let (pair_text, pair_color) = if remote.paired {
        ("Mission Control paired", palette.status_success)
    } else {
        ("Mission Control not paired", palette.text_tertiary)
    };
    text(
        canvas,
        &pair_font,
        pair_text,
        260,
        REMOTE_BAND_Y + 28,
        pair_color,
    );
}

/// Paint the cellular band: signal bars + RSRP/RSRQ/SINR + band/IP/tech.
fn render_cellular_band(canvas: &mut Canvas, palette: &Palette, modem: &UplinkCtx) {
    let rsrp = modem.rsrp_dbm;
    let rsrq = modem.rsrq_db;
    let sinr = modem.sinr_db;
    let band = modem.band.clone().unwrap_or_else(|| "--".to_string());
    let ip = modem.ip.clone().unwrap_or_else(|| "--".to_string());
    let tech = modem
        .tech
        .clone()
        .unwrap_or_else(|| "--".to_string())
        .to_ascii_uppercase();
    let bars = bars_for_rsrp(rsrp);

    // Signal bars graphic at left (four ascending outlined rects).
    let bars_x = 12;
    let bars_y = CELL_BAND_Y + 8;
    let bar_w = 8;
    let bar_gap = 3;
    for i in 0..4 {
        let h = 8 + i * 6;
        let x0 = bars_x + i * (bar_w + bar_gap);
        let y0 = bars_y + (28 - h);
        let color = if i < bars {
            palette.accent_primary
        } else {
            palette.bg_tertiary
        };
        fill_rect_outline(
            canvas,
            x0,
            y0,
            x0 + bar_w - 1,
            bars_y + 28,
            color,
            palette.border_default,
        );
    }

    let body_font = LoadedFont::new(FontFace::MonoRegular, 11);
    let head_font = LoadedFont::new(FontFace::SansBold, 12);
    let rsrp_text = match rsrp {
        Some(v) => format!("rsrp {}", v as i64),
        None => "rsrp --".to_string(),
    };
    let rsrq_text = match rsrq {
        Some(v) => format!("rsrq {}", v as i64),
        None => "rsrq --".to_string(),
    };
    let sinr_text = match sinr {
        Some(v) => format!("sinr {}", v as i64),
        None => "sinr --".to_string(),
    };
    let text_x = bars_x + 4 * (bar_w + bar_gap) + 16;
    text(
        canvas,
        &head_font,
        &format!("{tech} · band {band}"),
        text_x,
        CELL_BAND_Y + 6,
        palette.text_primary,
    );
    text(
        canvas,
        &body_font,
        &format!("{rsrp_text} · {rsrq_text} · {sinr_text}"),
        text_x,
        CELL_BAND_Y + 22,
        palette.text_secondary,
    );
    text(
        canvas,
        &body_font,
        &format!("ip {ip}"),
        text_x,
        CELL_BAND_Y + 38,
        palette.text_secondary,
    );
}

/// What the band below the cloud shows when no modem is present: the uplink
/// the agent reports. `(headline, detail)`; an unreported uplink is unknown,
/// never "No WAN uplink".
fn wan_summary(network: &NetworkCtx) -> (String, Option<String>) {
    let reach = match network.uplink_reachable {
        Some(true) => "internet reachable",
        Some(false) => "internet unreachable",
        None => "reachability unknown",
    };
    let wifi = &network.wifi_client;
    match network.uplink_type.as_deref() {
        Some("eth") => ("Ethernet uplink".to_string(), Some(reach.to_string())),
        Some("wifi") => {
            let ssid = wifi.ssid.clone().unwrap_or_else(|| "--".to_string());
            let detail = match wifi.signal_dbm {
                Some(s) => format!("signal {} dBm · {reach}", s as i64),
                None => reach.to_string(),
            };
            (format!("WiFi uplink: {ssid}"), Some(detail))
        }
        Some("none") => ("No WAN uplink".to_string(), None),
        Some(other) => (format!("{other} uplink"), Some(reach.to_string())),
        None => ("Uplink state unknown".to_string(), None),
    }
}

/// Paint the uplink the agent reports when no modem is up.
fn render_wifi_fallback(
    canvas: &mut Canvas,
    palette: &Palette,
    network: &NetworkCtx,
    modem: &UplinkCtx,
) {
    let body_font = LoadedFont::new(FontFace::MonoRegular, 12);
    let head_font = LoadedFont::new(FontFace::SansBold, 12);
    let (headline, detail) = wan_summary(network);
    let known = network.uplink_type.as_deref().is_some_and(|t| t != "none");
    text(
        canvas,
        &head_font,
        &headline,
        12,
        CELL_BAND_Y + 12,
        if known {
            palette.text_primary
        } else {
            palette.text_tertiary
        },
    );
    if let Some(detail) = detail {
        text(
            canvas,
            &body_font,
            &detail,
            12,
            CELL_BAND_Y + 30,
            palette.text_secondary,
        );
    } else if let Some(reason) = modem.reason.as_deref().filter(|r| !r.is_empty()) {
        text(
            canvas,
            &body_font,
            &format!("modem: {reason}"),
            12,
            CELL_BAND_Y + 30,
            palette.text_tertiary,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::palette::DARK;
    use crate::pages::PANEL_W;

    #[test]
    fn uplink_renders_with_back_zone() {
        let page = UplinkDetailPage;
        let ctx = PageContext::default();
        let c = page.render(&ctx, &DARK);
        assert_eq!(c.width(), PANEL_W);
        let zones = page.hit_zones(&ctx);
        assert_eq!(zones.len(), 1);
        assert_eq!(zones[0].action, HitAction::Back);
    }

    #[test]
    fn remote_label_buckets() {
        let mut remote = RemoteCtx::default();
        assert_eq!(remote_state_label(&remote), ("REMOTE —", Severity::Muted));
        remote.tailscale = TailscaleReach::Absent;
        assert_eq!(
            remote_state_label(&remote),
            ("ON MY NETWORK", Severity::Muted)
        );
        remote.tailscale = TailscaleReach::NeedsLogin;
        assert_eq!(
            remote_state_label(&remote),
            ("TAILSCALE DOWN", Severity::Warn)
        );
        remote.tailscale = TailscaleReach::WaitingApproval;
        assert_eq!(
            remote_state_label(&remote),
            ("AWAITING APPROVAL", Severity::Warn)
        );
        remote.tailscale = TailscaleReach::Running;
        assert_eq!(remote_state_label(&remote), ("TAILSCALE UP", Severity::Ok));
    }

    /// An uplink the agent reports as Ethernet is shown as Ethernet, and an
    /// unreported one as unknown; only a reported `none` is "No WAN uplink".
    #[test]
    fn the_wan_band_follows_the_reported_uplink() {
        let mut network = NetworkCtx::default();
        assert_eq!(wan_summary(&network).0, "Uplink state unknown");
        network.uplink_type = Some("eth".to_string());
        network.uplink_reachable = Some(true);
        assert_eq!(
            wan_summary(&network),
            (
                "Ethernet uplink".to_string(),
                Some("internet reachable".to_string())
            )
        );
        network.uplink_type = Some("none".to_string());
        assert_eq!(wan_summary(&network).0, "No WAN uplink");
    }

    #[test]
    fn rsrp_to_bars() {
        assert_eq!(bars_for_rsrp(None), 0);
        assert_eq!(bars_for_rsrp(Some(-85.0)), 4);
        assert_eq!(bars_for_rsrp(Some(-95.0)), 3);
        assert_eq!(bars_for_rsrp(Some(-105.0)), 2);
        assert_eq!(bars_for_rsrp(Some(-120.0)), 1);
    }

    #[test]
    fn cellular_band_renders_when_modem_present() {
        let page = UplinkDetailPage;
        let mut ctx = PageContext::default();
        ctx.uplink.modem_present = true;
        ctx.uplink.rsrp_dbm = Some(-92.0);
        ctx.uplink.rsrq_db = Some(-11.0);
        ctx.uplink.sinr_db = Some(8.0);
        ctx.uplink.band = Some("3".to_string());
        ctx.uplink.ip = Some("10.64.0.2".to_string());
        ctx.uplink.tech = Some("lte".to_string());
        let c = page.render(&ctx, &DARK);
        assert_eq!(c.width(), PANEL_W);
    }

    #[test]
    fn wifi_fallback_renders_when_no_modem() {
        let page = UplinkDetailPage;
        let mut ctx = PageContext::default();
        ctx.network.uplink_type = Some("wifi".to_string());
        ctx.network.wifi_client.connected = true;
        ctx.network.wifi_client.ssid = Some("HomeNetwork".to_string());
        ctx.network.wifi_client.signal_dbm = Some(-47.0);
        let c = page.render(&ctx, &DARK);
        assert_eq!(c.width(), PANEL_W);
    }
}
