//! Settings page: ACCESS & SECURITY › Pairing. The pairing state from
//! `GET /api/pairing/info`, the address to add this node at in Mission
//! Control, `U` to unpair (typed confirm, `POST /api/pairing/unpair`), and `y`
//! to copy the address.

use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::Frame;
use serde_json::Value;

use super::kit;
use crate::app::{Core, FrameOut, Hit};
use crate::keymap::{Command, PageKeys};
use crate::overlay::{Overlay, OverlayResult, Ret};
use crate::poll::{ResourceId, Sub};
use crate::settings::page::{Bespoke, BespokeId};
use crate::settings::rows_view::{self, Item, RowsState};
use crate::toast::ToastKind;
use crate::worker::{Purpose, Reply, Request, Route};

fn route() -> Route {
    Route::page(BespokeId::Pairing.id())
}

#[derive(Default)]
pub struct Page {
    rows: RowsState,
    busy: bool,
}

fn info(core: &Core) -> Option<&Value> {
    core.value(&ResourceId::PairingInfo)
}

fn paired(core: &Core) -> bool {
    info(core)
        .and_then(|v| v.get("paired"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// The address Mission Control reaches this node at: its mDNS name.
fn host(core: &Core) -> Option<String> {
    kit::text(info(core), "mdns_host").map(str::to_string)
}

impl Page {
    fn items(&self, core: &Core) -> Vec<Item> {
        let t = &core.theme;
        let v = info(core);
        let mut items = vec![Item::Header("Pairing".into())];
        if let Some(note) = kit::resource_note(core, &ResourceId::PairingInfo, "the pairing state")
        {
            items.push(note);
        }
        let is_paired = paired(core);
        items.push(Item::Text(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{:<20}  ", "Paired"), t.dim()),
            if is_paired {
                Span::styled(format!("{} paired", core.sym.ok), t.chip(t.success()))
            } else {
                Span::styled(format!("{} not paired", core.sym.info), t.text())
            },
        ])));
        if let Some(h) = host(core) {
            items.push(Item::Text(Line::from("")));
            items.push(Item::Text(Line::from(vec![
                Span::raw("  "),
                Span::styled(format!("{:<20}  ", "Host"), t.dim()),
                Span::styled(h, t.accent_bold().add_modifier(Modifier::BOLD)),
            ])));
            if !is_paired {
                items.push(rows_view::note(
                    core,
                    "Add this node in Mission Control: open Add a node and pick it from the list, or type this host.",
                    false,
                ));
            }
            items.push(Item::Text(Line::from("")));
        }
        if let Some(owner) = kit::text(v, "owner_id") {
            items.push(rows_view::info(core, "Owner", owner.to_string()));
        }
        if let Some(at) = v.and_then(|v| v.get("paired_at")).and_then(Value::as_f64) {
            items.push(rows_view::info(core, "Paired at", kit::utc(at as i64)));
        }
        if let Some(id) = kit::text(v, "device_id") {
            items.push(rows_view::info(core, "Device ID", id.to_string()));
        }
        items.push(Item::Header("Actions".into()));
        if self.busy {
            items.push(rows_view::note(
                core,
                format!("{} Working…", core.sym.spinner_frame(core.frame as usize)),
                false,
            ));
        }
        if host(core).is_some() {
            items.push(kit::action(core, "copy", "Copy the host", "y"));
        }
        if is_paired {
            items.push(kit::action(
                core,
                "unpair",
                "Unpair this agent",
                "U · type unpair to confirm",
            ));
        }
        items
    }

    fn unpair(core: &mut Core) {
        if !paired(core) {
            core.toast(ToastKind::Info, "This agent is not paired");
            return;
        }
        if !core.guard_disarmed() {
            return;
        }
        core.open(Overlay::typed_confirm(
            Ret::new(route(), "unpair"),
            "Unpair this agent?",
            vec![
                "Clears the pairing key.".into(),
                "Mission Control loses access until the agent is paired again.".into(),
                "Type unpair to confirm.".into(),
            ],
            "unpair",
        ));
    }

    fn copy_host(core: &mut Core) {
        match host(core) {
            Some(h) => core.copy(&h),
            None => core.toast(ToastKind::Info, "No host reported yet"),
        }
    }
}

impl Bespoke for Page {
    fn subs(&self, _core: &Core) -> Vec<Sub> {
        vec![Sub::every_ms(
            ResourceId::PairingInfo,
            "/api/pairing/info",
            5000,
        )]
    }

    fn keys(&self) -> Option<PageKeys> {
        Some(PageKeys::Pairing)
    }

    fn on_command(&mut self, core: &mut Core, cmd: Command) -> bool {
        let items = self.items(core);
        if kit::nav(&mut self.rows, &items, cmd) {
            return true;
        }
        match cmd {
            Command::Unpair => Self::unpair(core),
            Command::Copy => Self::copy_host(core),
            Command::Activate => match self.rows.focused_key(&items) {
                Some("copy") => Self::copy_host(core),
                Some("unpair") => Self::unpair(core),
                _ => {}
            },
            _ => return false,
        }
        true
    }

    fn on_overlay(&mut self, core: &mut Core, ret: Ret, result: OverlayResult) {
        if let ("unpair", OverlayResult::Confirmed) = (ret.tag, result) {
            if !core.guard_disarmed() {
                return;
            }
            self.busy = true;
            core.submit(Request::new(
                "POST",
                "/api/pairing/unpair",
                route(),
                Purpose::Page {
                    tag: "unpair",
                    data: Value::Null,
                },
            ));
        }
    }

    fn on_reply(&mut self, core: &mut Core, reply: Reply) {
        let Purpose::Page { tag, .. } = reply.purpose else {
            return;
        };
        self.busy = false;
        match (tag, &reply.result) {
            ("unpair", Ok(_)) => core.toast(ToastKind::Success, "Unpaired"),
            ("unpair", Err(e)) => core.toast_error("Unpair failed", e),
            _ => return,
        }
        core.fetch_now(ResourceId::PairingInfo);
    }

    fn on_click(&mut self, core: &mut Core, hit: &Hit) {
        let items = self.items(core);
        kit::click(&mut self.rows, &items, hit);
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, out: &mut FrameOut) {
        let items = self.items(core);
        rows_view::render(f, area, core, &items, &mut self.rows, "pairing:", true, out);
    }

    fn context_line(&self, core: &Core) -> Option<String> {
        let items = self.items(core);
        match self.rows.focused_key(&items)? {
            "copy" => Some("Copy the host to type into Mission Control".into()),
            "unpair" => Some("Clear the pairing; refused while the vehicle is armed".into()),
            _ => None,
        }
    }

    fn animating(&self, _core: &Core) -> bool {
        self.busy
    }
}
