//! Which page is shown, and which page state a key, a reply or an overlay
//! result belongs to.

use serde_json::Value;
use tui_input::Input;

use super::sidebar::{self, Entry};
use super::{SettingsTab, PLUGIN_ROUTE};
use crate::app::Core;
use crate::settings::page::Bespoke;
use crate::settings::plugin_rows::{self, PluginConfigPane};
use crate::settings::registry::{self, PageBody, PAGES};
use crate::worker::Route;

impl SettingsTab {
    pub(super) fn entry(&self, core: &Core, id: &str) -> Option<Entry> {
        sidebar::entries(core).into_iter().find(|e| e.id == id)
    }

    /// The focused page: the selected one, else the first shown.
    pub(super) fn current(&self, core: &Core) -> Entry {
        let entries = sidebar::entries(core);
        let pos = entries.iter().position(|e| e.id == self.page).unwrap_or(0);
        entries.into_iter().nth(pos).unwrap_or_else(|| Entry {
            id: PAGES[0].id.to_string(),
            title: PAGES[0].title.to_string(),
            group: PAGES[0].group,
            body: PAGES[0].body,
        })
    }

    pub(super) fn select(&mut self, core: &mut Core, id: String) {
        if id == self.page {
            return;
        }
        self.page = id;
        self.filter = Input::default();
        self.filtering = false;
        self.sync_plugins(core);
        let entry = self.current(core);
        if let Some(page) = self.bespoke_mut(&entry) {
            page.on_activate(core);
        }
    }

    pub(super) fn step_page(&mut self, core: &mut Core, forward: bool) {
        let entries = sidebar::entries(core);
        if entries.is_empty() {
            return;
        }
        let cur = self.current(core);
        let pos = entries.iter().position(|e| e.id == cur.id).unwrap_or(0);
        let n = entries.len();
        let next = if forward {
            (pos + 1) % n
        } else {
            (pos + n - 1) % n
        };
        self.select(core, entries[next].id.clone());
    }

    /// Keep one config pane per configurable extension.
    pub(super) fn sync_plugins(&mut self, core: &Core) {
        let ids: Vec<String> = plugin_rows::configurable(core)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        self.plugins
            .retain(|p| ids.iter().any(|id| id == p.plugin_id()));
        for id in ids {
            if !self.plugins.iter().any(|p| p.plugin_id() == id) {
                self.plugins
                    .push(PluginConfigPane::new(id, Route::page(PLUGIN_ROUTE)));
            }
        }
    }

    pub(super) fn pane_mut(&mut self, plugin: &str) -> Option<&mut PluginConfigPane> {
        self.plugins.iter_mut().find(|p| p.plugin_id() == plugin)
    }

    pub(super) fn bespoke(&self, entry: &Entry) -> Option<&dyn Bespoke> {
        match entry.body {
            PageBody::Bespoke(b) => Some(self.pages.get(b)),
            PageBody::Plugin => {
                let id = entry.plugin_id()?;
                self.plugins
                    .iter()
                    .find(|p| p.plugin_id() == id)
                    .map(|p| p as &dyn Bespoke)
            }
            _ => None,
        }
    }

    pub(super) fn bespoke_mut(&mut self, entry: &Entry) -> Option<&mut dyn Bespoke> {
        match entry.body {
            PageBody::Bespoke(b) => Some(self.pages.get_mut(b)),
            PageBody::Plugin => {
                let id = entry.plugin_id()?.to_string();
                self.pane_mut(&id).map(|p| p as &mut dyn Bespoke)
            }
            _ => None,
        }
    }

    /// The page a routed reply or overlay belongs to.
    pub(super) fn routed_mut(
        &mut self,
        core: &Core,
        page: &str,
        data: Option<&Value>,
    ) -> Option<&mut dyn Bespoke> {
        if page == PLUGIN_ROUTE {
            let named = data
                .and_then(|d| d.get("plugin"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| self.current(core).plugin_id().map(str::to_string))?;
            return self.pane_mut(&named).map(|p| p as &mut dyn Bespoke);
        }
        let b = registry::bespoke_by_id(page)?;
        Some(self.pages.get_mut(b))
    }
}
