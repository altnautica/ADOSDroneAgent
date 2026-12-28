//! The Fleet tab of a ground station: its router, hotspots and radio groups, every
//! drone it hosts with how that drone is reached and what it streams, and the
//! actions on them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ratatui::layout::Rect;
use ratatui::Frame;

use crate::app::{Core, FrameOut, Hit, Tab, TabId, STALE_AFTER};
use crate::keymap::{Command, Ctx, PageKeys};
use crate::model::fleet::{Fleet, Invite, Member};
use crate::overlay::{OverlayResult, Ret};
use crate::poll::{ResourceId, Sub};
use crate::worker::{Reply, Route};

mod actions;
mod focus;
mod join_file;
mod links;
mod replies;
mod view;

const ROUTE: Route = Route::tab(TabId::Fleet);
/// How long the ground station may take to answer; an action that needs longer
/// says so where it is sent.
const ACTION_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct FleetTab {
    /// The last good read of the fleet.
    fleet: Option<Fleet>,
    /// Why the last read could not be understood.
    unreadable: Option<String>,
    invite: Option<Invite>,
    /// The selected drone, kept by id: its row moves when another leaves.
    selected: Option<String>,
    /// Where the selection was, for when its drone is gone.
    row: usize,
    /// The first drawn row.
    offset: usize,
    focus: focus::Focus,
}

impl FleetTab {
    fn members(&self) -> &[Member] {
        self.fleet.as_ref().map_or(&[], |f| &f.members)
    }

    fn selected_row(&self) -> Option<usize> {
        let members = self.members();
        let by_id = self
            .selected
            .as_ref()
            .and_then(|id| members.iter().position(|m| m.device_id == *id));
        by_id.or_else(|| members.len().checked_sub(1).map(|last| self.row.min(last)))
    }

    fn selected_member(&self) -> Option<&Member> {
        self.members().get(self.selected_row()?)
    }

    fn select(&mut self, row: usize) {
        if let Some(id) = self.members().get(row).map(|m| m.device_id.clone()) {
            self.selected = Some(id);
            self.row = row;
        }
    }

    fn step(&mut self, delta: isize) {
        if let Some(row) = self.selected_row() {
            let last = self.members().len() - 1;
            self.select(row.saturating_add_signed(delta).min(last));
        }
    }

    /// Why the drawn readings are not current; `None` while they are.
    fn old(&self, core: &Core) -> Option<String> {
        if let Some(why) = &self.unreadable {
            return Some(why.clone());
        }
        let slot = core.slot(&ResourceId::FleetMembers)?;
        if let Some(e) = &slot.error {
            return Some(e.clone());
        }
        (core.now.saturating_duration_since(slot.at) > STALE_AFTER)
            .then(|| "no answer from the ground station".into())
    }

    /// The ground station's clock in unix milliseconds: this machine's own
    /// when they are the same machine, else what the readings show.
    fn station_now_ms(&self, core: &Core) -> u64 {
        let here = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        if !core.target.remote {
            return here;
        }
        let read_at = core.slot(&ResourceId::FleetMembers).map(|s| s.at);
        let since_read = read_at.map_or(0, |at| {
            core.now.saturating_duration_since(at).as_millis() as u64
        });
        self.fleet
            .as_ref()
            .and_then(Fleet::station_now_ms)
            .map_or(here, |ms| ms + since_read)
    }
}

impl Tab for FleetTab {
    fn ctx(&self, _core: &Core) -> Vec<Ctx> {
        vec![Ctx::Page(PageKeys::Fleet), Ctx::List]
    }

    fn subs(&self, _core: &Core) -> Vec<Sub> {
        vec![
            Sub::every_ms(
                ResourceId::FleetMembers,
                "/api/v1/ground-station/fleet/members",
                1000,
            ),
            Sub::every_ms(
                ResourceId::FleetInvite,
                "/api/v1/ground-station/fleet/invite",
                5000,
            ),
        ]
    }

    fn on_deactivate(&mut self, core: &mut Core) {
        self.focus.release_all(core);
    }

    fn on_resource(&mut self, core: &mut Core, id: &ResourceId) {
        // A failed read keeps the last good body, which is already here.
        let Some(value) = core
            .slot(id)
            .filter(|s| s.error.is_none())
            .and_then(|s| s.value.clone())
        else {
            return;
        };
        match id {
            ResourceId::FleetMembers => match serde_json::from_value::<Fleet>(value) {
                Ok(fleet) => {
                    self.unreadable = None;
                    self.fleet = Some(fleet);
                }
                Err(e) => self.unreadable = Some(format!("the fleet cannot be read: {e}")),
            },
            ResourceId::FleetInvite => self.invite = serde_json::from_value(value).ok(),
            _ => {}
        }
    }

    fn tick(&mut self, core: &mut Core) {
        self.focus.renew(core);
    }

    fn on_command(&mut self, core: &mut Core, cmd: Command) -> bool {
        match cmd {
            Command::Up => self.step(-1),
            Command::Down => self.step(1),
            Command::PageUp => self.step(-10),
            Command::PageDown => self.step(10),
            Command::Top => self.step(isize::MIN),
            Command::Bottom => self.step(isize::MAX),
            Command::Activate => self.toggle_focus(core),
            Command::ControlsHere => self.controls_here(core),
            Command::ControlsOff => self.controls_off(core),
            Command::VideoTier => self.pick_tier(core),
            Command::MoveDrone => self.pick_radio(core),
            Command::RestartVideo => self.restart_video(core),
            Command::Edit => self.ask_name(core),
            Command::Delete => self.ask_remove(core),
            Command::Rebalance => self.ask_rebalance(core),
            Command::JoinFile => self.ask_join_path(core),
            Command::ReleaseSlot => self.pick_reserved(core),
            _ => return false,
        }
        core.dirty = true;
        true
    }

    fn on_overlay(&mut self, core: &mut Core, ret: Ret, result: OverlayResult) {
        self.overlay_result(core, ret, result);
    }

    fn on_reply(&mut self, core: &mut Core, reply: Reply) {
        self.reply(core, reply);
    }

    fn on_click(&mut self, core: &mut Core, hit: &Hit) {
        if let Hit::Row(i) = hit {
            self.select(*i);
            core.dirty = true;
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, out: &mut FrameOut) {
        view::render(self, f, area, core, out);
    }

    fn context_line(&self, _core: &Core) -> Option<String> {
        self.selected_member().map(view::detail)
    }

    fn status_hint(&self, _core: &Core) -> Option<String> {
        self.selected_row()
            .map(|row| format!("{}/{}", row + 1, self.members().len()))
    }
}

#[cfg(test)]
mod tests;
