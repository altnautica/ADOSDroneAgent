//! Settings page: SYSTEM & SAFETY › Display (ground station). The HDMI kiosk's
//! switch and resolution (`/api/v1/ground-station/display`), and a read-only
//! view of `GET /api/v1/setup/display/options`: the active display and the
//! overlays this board's HAL profile supports.

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::Frame;
use serde_json::{json, Value};

use super::kit;
use crate::app::{Core, FrameOut, Hit};
use crate::keymap::Command;
use crate::overlay::{Overlay, OverlayResult, Ret};
use crate::poll::{ResourceId, Sub};
use crate::settings::page::{Bespoke, BespokeId};
use crate::settings::row::{self, EditRow};
use crate::settings::rows_view::{self, Item, RowsState};
use crate::settings::schema::Kind;
use crate::toast::ToastKind;
use crate::worker::{Purpose, Reply, Request, Route};

const ROUTE: Route = Route::page("display");
const DISPLAY_PATH: &str = "/api/v1/ground-station/display";
const RESOLUTIONS: &[&str] = &["auto", "720p", "1080p"];
const CONFIRM_OFF: &str = "kiosk_off";

#[derive(Default)]
pub struct Page {
    rows: RowsState,
}

/// The kiosk rows, keyed by their `PUT .../display` field.
fn kiosk_rows(display: &Value) -> [EditRow; 2] {
    [
        kit::row(
            "kiosk_enabled",
            "Show the kiosk",
            "Run the cockpit full screen on this ground station's HDMI output.",
            Kind::Bool,
            display.get("kiosk_enabled").cloned(),
        ),
        kit::row(
            "resolution",
            "Resolution",
            "Output mode of the HDMI kiosk. Auto uses the screen's preferred mode.",
            kit::enum_of(RESOLUTIONS),
            display.get("resolution").cloned(),
        ),
    ]
}

/// Write one kiosk field.
fn put_field(core: &mut Core, field: &str, value: Value) {
    core.submit(
        Request::new(
            "PUT",
            DISPLAY_PATH,
            ROUTE,
            Purpose::Page {
                tag: "kiosk",
                data: json!(field),
            },
        )
        .body(json!({ field: value })),
    );
}

/// Apply an edited kiosk row. Turning the kiosk off blanks the screen an
/// operator may be flying from, so that one is confirmed first.
fn write(core: &mut Core, field: &str, value: Value) {
    if field == "kiosk_enabled" && value == Value::Bool(false) {
        core.open(Overlay::confirm(
            Ret::new(ROUTE, CONFIRM_OFF),
            "Turn off the kiosk?",
            vec!["The HDMI screen goes blank until the kiosk is turned on again.".into()],
        ));
    } else {
        put_field(core, field, value);
    }
}

fn items(core: &Core) -> Vec<Item> {
    let t = &core.theme;
    let mut items = vec![Item::Header("HDMI kiosk".into())];
    match core.value(&ResourceId::GsDisplay) {
        Some(display) => items.extend(kiosk_rows(display).map(Item::Row)),
        None => items.extend(kit::resource_note(
            core,
            &ResourceId::GsDisplay,
            "the kiosk settings",
        )),
    }
    items.push(Item::Header("Display hardware".into()));
    items.push(rows_view::note(
        core,
        "Installing an overlay edits the boot config and needs a reboot; run it from the installer with --upgrade --display <id>.",
        false,
    ));
    if let Some(note) = kit::resource_note(core, &ResourceId::DisplayOptions, "the display options")
    {
        items.push(note);
        return items;
    }
    let opts = core.value(&ResourceId::DisplayOptions);
    let current = kit::text(opts, "current.display_id")
        .unwrap_or("none")
        .to_string();
    items.push(rows_view::info(core, "Active", current.clone()));
    let board = kit::text(opts, "board_id").unwrap_or("unknown");
    let supported = opts
        .and_then(|o| o.get("supported"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    items.push(Item::Header(format!("Supported on this board ({board})")));
    if supported.is_empty() {
        items.push(rows_view::note(
            core,
            "No display overlays declared in this board's HAL profile.",
            false,
        ));
    }
    for d in &supported {
        let id = d.get("id").and_then(Value::as_str).unwrap_or_default();
        let mut detail = d
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if let Some(res) = d
            .get("resolution")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            detail.push_str(&format!(" · {res}"));
        }
        if let Some(chip) = d
            .get("touch_chip")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            detail.push_str(&format!(" · touch {chip}"));
        }
        let mut spans = vec![Span::styled(format!("{id:<20}"), t.text())];
        if id == current {
            spans.push(Span::styled(
                format!("{} active  ", core.sym.ok),
                t.chip(t.success()),
            ));
        }
        spans.push(Span::styled(detail, t.dim()));
        items.push(Item::Entry {
            key: id.to_string(),
            line: Line::from(spans),
        });
    }
    items
}

impl Bespoke for Page {
    fn subs(&self, _core: &Core) -> Vec<Sub> {
        vec![
            Sub::every_ms(ResourceId::GsDisplay, DISPLAY_PATH, 5000),
            Sub::every_ms(
                ResourceId::DisplayOptions,
                "/api/v1/setup/display/options",
                60_000,
            ),
        ]
    }

    fn on_command(&mut self, core: &mut Core, cmd: Command) -> bool {
        let list = items(core);
        if kit::nav(&mut self.rows, &list, cmd) {
            return true;
        }
        if let Some(row) = self.rows.focused_row(&list).cloned() {
            match cmd {
                Command::Activate if row.kind != Kind::Bool => {
                    kit::open_editor(core, ROUTE, &row);
                    return true;
                }
                Command::Left | Command::Right | Command::Activate => {
                    let forward = cmd != Command::Left;
                    if let Some(next) = row::cycle(&row.kind, row.value.as_ref(), forward) {
                        write(core, &row.key, next);
                    }
                    return true;
                }
                _ => {}
            }
        }
        match cmd {
            Command::Copy => match self.rows.focused_key(&list) {
                Some(id) => {
                    let id = id.to_string();
                    core.copy(&id);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    fn on_overlay(&mut self, core: &mut Core, ret: Ret, result: OverlayResult) {
        match (ret.tag, &result) {
            (CONFIRM_OFF, OverlayResult::Confirmed) => {
                put_field(core, "kiosk_enabled", json!(false));
            }
            (kit::CONFIG_EDIT, _) => {
                let list = items(core);
                let row = kit::find_row(&list, ret.data.as_str().unwrap_or_default());
                if let Some((row, Some(Ok(value)))) =
                    row.map(|r| (r, row::value_from_result(&r.kind, &result)))
                {
                    write(core, &row.key, value);
                }
            }
            _ => {}
        }
    }

    fn on_reply(&mut self, core: &mut Core, reply: Reply) {
        let Purpose::Page { tag: "kiosk", data } = &reply.purpose else {
            return;
        };
        let row = format!(
            "{}{}",
            kit::prefix(BespokeId::Display.id()),
            data.as_str().unwrap_or_default()
        );
        match &reply.result {
            Ok(_) => core.toast(ToastKind::Success, "Kiosk settings saved."),
            Err(e) => core.toast(
                ToastKind::Error,
                format!("Could not change the kiosk: {}", kit::detail_text(e)),
            ),
        }
        core.flash(row, reply.result.is_ok());
        core.fetch_now(ResourceId::GsDisplay);
    }

    fn on_click(&mut self, core: &mut Core, hit: &Hit) {
        let list = items(core);
        kit::click(&mut self.rows, &list, hit);
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, out: &mut FrameOut) {
        let list = items(core);
        rows_view::render(f, area, core, &list, &mut self.rows, "display:", true, out);
    }

    fn context_line(&self, core: &Core) -> Option<String> {
        let list = items(core);
        if let Some(row) = self.rows.focused_row(&list) {
            return Some(row.help.clone());
        }
        self.rows
            .focused_key(&list)
            .map(|id| format!("Install with the installer: --upgrade --display {id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::test_app;

    /// Turning the kiosk off asks first; the resolution and turning it on do
    /// not.
    #[test]
    fn only_turning_the_kiosk_off_is_confirmed() {
        let mut app = test_app();
        write(&mut app.core, "kiosk_enabled", json!(true));
        write(&mut app.core, "resolution", json!("720p"));
        assert!(app.core.overlays.is_empty());
        write(&mut app.core, "kiosk_enabled", json!(false));
        assert!(matches!(
            app.core.overlays.last(),
            Some(Overlay::Confirm(_))
        ));
    }

    #[test]
    fn the_kiosk_rows_carry_the_stored_values() {
        let mut app = test_app();
        kit::put(
            &mut app.core,
            ResourceId::GsDisplay,
            json!({"kiosk_enabled": false, "resolution": "1080p", "kiosk_target_url": null}),
        );
        let list = items(&app.core);
        let value = |key| kit::find_row(&list, key).and_then(|r| r.value.clone());
        assert_eq!(value("kiosk_enabled"), Some(json!(false)));
        assert_eq!(value("resolution"), Some(json!("1080p")));
    }
}
