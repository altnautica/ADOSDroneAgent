//! The UPLINK / REMOTE tile and its early-life PAIR DRONE variant.

use embedded_graphics::pixelcolor::Rgb888;

use super::text::{fit_font, truncate_to_width};
use crate::graphics::fonts::{FontFace, LoadedFont};
use crate::graphics::palette::Palette;
use crate::graphics::primitives::{text, Canvas};
use crate::graphics::qr::render_qr;
use crate::graphics::status_dot::draw_dot;
use crate::pages::{NetworkCtx, PageContext, RemoteCtx, TailscaleReach};
use crate::widgets::draw_tile;

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_uplink_tile(
    canvas: &mut Canvas,
    palette: &Palette,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    network: &NetworkCtx,
    remote: &RemoteCtx,
) {
    let (bx, by, bw, _bh) = draw_tile(canvas, palette, x, y, w, h, "Uplink / Remote", "");

    // Uplink status row.
    let (dot_color, uplink_label) = uplink_status(palette, network);
    draw_dot(canvas, bx + 7, by + 14, dot_color, 6, palette.bg_primary);
    let label_font = LoadedFont::new(FontFace::SansBold, 14);
    text(
        canvas,
        &label_font,
        &uplink_label,
        bx + 22,
        by + 6,
        palette.text_primary,
    );

    // Tailscale row: up/down plus the node's short tailnet name.
    let row_font = LoadedFont::new(FontFace::SansRegular, 12);
    text(
        canvas,
        &row_font,
        "Tailscale",
        bx,
        by + 38,
        palette.text_secondary,
    );
    let (ts_color, ts_label) = tailscale_status(palette, remote);
    let value_x = bx + 90;
    let value_face = FontFace::SansBold;
    let value_font = LoadedFont::new(value_face, 13);
    let ts_label = truncate_to_width(value_face, 13, &ts_label, (bw - 90).max(0));
    text(canvas, &value_font, &ts_label, value_x, by + 38, ts_color);

    // Mission Control pair status.
    text(
        canvas,
        &row_font,
        "Mission Control",
        bx,
        by + 60,
        palette.text_secondary,
    );
    if remote.paired {
        text(
            canvas,
            &value_font,
            "✓ paired",
            bx + 110,
            by + 60,
            palette.status_success,
        );
    } else {
        text(
            canvas,
            &row_font,
            "—",
            bx + 110,
            by + 60,
            palette.text_tertiary,
        );
    }
}

/// The uplink row's dot colour and label. An uplink the agent does not report
/// is unknown (`—`, tertiary), never OFFLINE: only a reported `none` is.
pub(super) fn uplink_status(palette: &Palette, network: &NetworkCtx) -> (Rgb888, String) {
    let Some(kind) = network.uplink_type.as_deref().map(str::to_ascii_lowercase) else {
        return (palette.text_tertiary, "—".to_string());
    };
    if kind == "none" {
        return (palette.status_error, "OFFLINE".to_string());
    }
    let color = match network.uplink_reachable {
        Some(true) => palette.status_success,
        Some(false) => palette.status_warning,
        None => palette.text_tertiary,
    };
    (color, kind)
}

/// The Tailscale row's colour and label: `up · <short name>` while connected,
/// otherwise what is in the way. No fresh state reads `—`, never "off".
pub(super) fn tailscale_status(palette: &Palette, remote: &RemoteCtx) -> (Rgb888, String) {
    match remote.tailscale {
        TailscaleReach::Unknown => (palette.text_tertiary, "—".to_string()),
        TailscaleReach::Absent => (palette.text_tertiary, "off".to_string()),
        TailscaleReach::NeedsLogin => (palette.status_warning, "down".to_string()),
        TailscaleReach::WaitingApproval => (palette.status_warning, "approval".to_string()),
        TailscaleReach::Running => {
            let label = match remote.tailscale_short_name() {
                Some(name) => format!("up · {name}"),
                None => "up".to_string(),
            };
            (palette.status_success, label)
        }
    }
}

// ── early-life: PAIR DRONE (replaces DRONE) ─────────────────────────

pub(super) fn draw_pair_drone_tile(
    canvas: &mut Canvas,
    palette: &Palette,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    ctx: &PageContext,
) {
    let (bx, by, bw, bh) = draw_tile(canvas, palette, x, y, w, h, "Pair drone", "");

    // QR to Mission Control's Add a node, prefilled with this node's address.
    // No reach name, no QR: a phone would land on a form with nothing in it.
    let host = ctx.pair_host();
    let qr_size = (bh - 8).clamp(0, 78);
    let qr = host.and_then(|_| render_qr(&ctx.pair_deep_link(), qr_size as u32, 2));
    let text_x = if let Some(qr) = qr.as_ref() {
        // The matrix is dark-on-light by QR convention; paint dark modules in
        // primary text over the dark ground and skip light modules.
        for py in 0..qr.size {
            for px in 0..qr.size {
                if qr.is_dark(px, py) {
                    canvas.put_pixel(bx + px as i32, by + 4 + py as i32, palette.text_primary);
                }
            }
        }
        bx + qr_size + 10
    } else {
        bx
    };
    let text_w = (bw - (text_x - bx)).max(0);

    // The node's address, auto-shrunk to the column.
    match host {
        Some(host) => {
            let shown = host.trim_start_matches("https://");
            let px = fit_font(FontFace::MonoBold, shown, text_w, 14, 9);
            let face = FontFace::MonoBold;
            let font = LoadedFont::new(face, px);
            let shown = truncate_to_width(face, px, shown, text_w);
            text(canvas, &font, &shown, text_x, by + 8, palette.text_primary);
        }
        None => {
            let font = LoadedFont::new(FontFace::SansBold, 13);
            text(
                canvas,
                &font,
                "waiting…",
                text_x,
                by + 8,
                palette.text_tertiary,
            );
        }
    }

    // Hint lines — measure-and-truncate so a long string never bleeds.
    let hint_face = FontFace::SansRegular;
    let hint_font = LoadedFont::new(hint_face, 11);
    let line1 = truncate_to_width(hint_face, 11, "Open Mission Control", text_w);
    let line2 = truncate_to_width(hint_face, 11, "→ Add a node", text_w);
    text(
        canvas,
        &hint_font,
        &line1,
        text_x,
        by + 38,
        palette.text_secondary,
    );
    text(
        canvas,
        &hint_font,
        &line2,
        text_x,
        by + 52,
        palette.text_secondary,
    );
}
