//! What the ground station answered, in words.

use serde_json::Value;

use super::FleetTab;
use crate::app::{error_text, Core, TabId};
use crate::poll::ResourceId;
use crate::rest::RestError;
use crate::toast::ToastKind;
use crate::worker::{Purpose, Reply};

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool) == Some(true)
}

fn reason(v: &Value) -> &str {
    v.get("reason")
        .and_then(Value::as_str)
        .unwrap_or("the ground station gave no reason")
}

fn ids<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    v.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// The code of a refusal.
fn code(error: &RestError) -> Option<&str> {
    error.body()?.pointer("/detail/error/code")?.as_str()
}

impl FleetTab {
    pub(super) fn name_of(&self, id: &str) -> String {
        self.fleet
            .as_ref()
            .map_or_else(|| id.to_string(), |f| f.name_of(id))
    }

    pub(super) fn reply(&mut self, core: &mut Core, reply: Reply) {
        let Purpose::Page { tag, data } = reply.purpose else {
            return;
        };
        let id = data["device_id"].as_str().unwrap_or_default();
        match tag {
            "focus" => self.focus_reply(core, id, reply.result),
            "focus_renew" => self.renew_reply(core, id, reply.result),
            // The lease lapses by itself when this one is lost.
            "focus_release" => {}
            "select" => self.select_reply(core, &data, reply.result),
            "join_file" => {
                match reply.result {
                    Ok(v) => {
                        self.save_join_file(core, data["path"].as_str().unwrap_or_default(), &v)
                    }
                    Err(e) => core.toast_error("Join file", &e),
                }
                core.fetch_now(ResourceId::FleetInvite);
            }
            _ => self.action_reply(core, tag, &data, reply.result),
        }
        core.fetch_now(ResourceId::FleetMembers);
    }

    fn select_reply(&self, core: &mut Core, asked: &Value, result: Result<Value, RestError>) {
        let error = match result {
            Ok(v) => {
                let now_on = v.get("device_id").and_then(Value::as_str);
                let text = match (now_on, asked["device_id"].is_null()) {
                    (Some(id), false) => format!("Station controls are on {}", self.name_of(id)),
                    // Clearing leaves them on the only drone there is.
                    (Some(id), true) => format!(
                        "Station controls stay on {}, the only drone",
                        self.name_of(id)
                    ),
                    (None, _) => "Station controls are on no drone".into(),
                };
                core.toast(ToastKind::Success, text);
                return;
            }
            Err(e) => e,
        };
        // Never ask over another question or page, whose keys would answer it.
        if code(&error) == Some("E_STICKS_IN_USE") && Self::can_ask(core) {
            self.ask_take_sticks(core, &asked["device_id"], error_text(&error));
        } else {
            core.toast_error("Station controls", &error);
        }
    }

    fn can_ask(core: &Core) -> bool {
        core.tab == TabId::Fleet && core.overlays.is_empty()
    }

    fn action_reply(
        &mut self,
        core: &mut Core,
        tag: &str,
        data: &Value,
        result: Result<Value, RestError>,
    ) {
        let id = data["device_id"].as_str().unwrap_or_default();
        let name = self.name_of(id);
        let (kind, text) = match (tag, result) {
            ("remove", Err(e)) if code(&e) == Some("E_DRONE_NOT_HEARD") && Self::can_ask(core) => {
                return self.ask_remove_unheard(core, id, error_text(&e));
            }
            (_, Err(e)) => (ToastKind::Error, format!("{name}: {}", error_text(&e))),
            // The answer names the tier in force, which focus or the
            // long-range radio can hold at another one than was asked for.
            ("tier", Ok(_)) => match data["tier"].as_str() {
                Some(tier) => (ToastKind::Success, format!("{name} is fixed at {tier}")),
                None => (ToastKind::Success, format!("{name} has an automatic tier")),
            },
            ("move", Ok(v)) if flag(&v, "moved") => {
                (ToastKind::Success, format!("{name} is moving"))
            }
            ("move", Ok(v)) => (
                ToastKind::Error,
                format!("{name} did not move: {}", reason(&v)),
            ),
            ("restart_video", Ok(v)) if flag(&v, "restarted") => {
                (ToastKind::Success, format!("{name} restarted its video"))
            }
            ("restart_video", Ok(_)) => (
                ToastKind::Error,
                format!("{name} did not restart its video"),
            ),
            ("rename", Ok(v)) => {
                let new = v.get("name").and_then(Value::as_str).unwrap_or(&name);
                (ToastKind::Success, format!("Renamed to {new}"))
            }
            ("remove" | "remove_unheard", Ok(v)) => {
                self.focus.forget(id);
                if !flag(&v, "removed") {
                    (ToastKind::Info, format!("{name} had already left"))
                } else if flag(&v, "confirmed") {
                    (ToastKind::Success, format!("{name} left the fleet"))
                } else {
                    let why = reason(&v);
                    let text = format!("{name} left the fleet, its slot stays reserved: {why}");
                    (ToastKind::Warn, text)
                }
            }
            ("release_slot", Ok(v)) => {
                let slot = &data["slot"];
                if flag(&v, "released") {
                    (ToastKind::Success, format!("Slot {slot} is free"))
                } else {
                    let text = format!("Slot {slot} was not reserved any more");
                    (ToastKind::Info, text)
                }
            }
            ("rebalance", Ok(v)) => {
                let (moved, armed) = (ids(&v, "moved").len(), ids(&v, "skipped_armed").len());
                let mut text = match moved {
                    0 => "No drone moved".to_string(),
                    n => format!("Moving {n} drone{}", if n == 1 { "" } else { "s" }),
                };
                if armed > 0 {
                    text.push_str(&format!(", {armed} armed left in place"));
                }
                (ToastKind::Success, text)
            }
            _ => return,
        };
        // A fleet-wide action has no drone to name.
        let text = text.trim_start_matches(": ").to_string();
        core.toast(kind, text);
    }

    fn focus_reply(&mut self, core: &mut Core, id: &str, result: Result<Value, RestError>) {
        let name = self.name_of(id);
        match result {
            // The operator left the page while the question was out.
            Ok(v) if flag(&v, "granted") && core.tab != TabId::Fleet => {
                self.focus.release(core, id)
            }
            Ok(v) if flag(&v, "granted") => {
                self.focus.keep(core.now, id);
                let mut text = format!("{name} is in focus");
                let released = ids(&v, "released");
                for other in released.iter().filter(|o| **o != id) {
                    if self.focus.holds(other) {
                        self.focus.release(core, other);
                    }
                }
                if !released.is_empty() {
                    let names: Vec<String> = released.iter().map(|o| self.name_of(o)).collect();
                    text.push_str(&format!("; {} made room", names.join(", ")));
                }
                core.toast(ToastKind::Success, text);
            }
            Ok(v) => core.toast(
                ToastKind::Error,
                format!("{name} not in focus: {}", reason(&v)),
            ),
            Err(e) => core.toast_error(&name, &e),
        }
    }

    fn renew_reply(&mut self, core: &mut Core, id: &str, result: Result<Value, RestError>) {
        let refused = match result {
            // Let go while the renewal was out, which took it back.
            Ok(v) if flag(&v, "granted") => {
                if !self.focus.holds(id) {
                    self.focus.release(core, id);
                }
                return;
            }
            Ok(v) => reason(&v).to_string(),
            // The ground station did not answer: the next renewal is the retry.
            Err(e) if e.code().is_none_or(|c| c >= 500) => return,
            Err(e) => error_text(&e),
        };
        if self.focus.holds(id) {
            self.focus.release(core, id);
            let name = self.name_of(id);
            core.toast(ToastKind::Warn, format!("{name} left focus: {refused}"));
        }
    }
}
