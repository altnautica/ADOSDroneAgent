//! Stop swarm on the Vehicle tab. While this node is in a swarm, `S` sends the
//! stop at once: the latch to this node, which spreads it over the swarm radio,
//! and Pause to this drone. The Pilot block then says per slot whether the stop
//! is confirmed ([`crate::model::swarm_stop`]). `R` asks first, then clears the
//! stop and hands this drone back to the swarm.

use std::time::Instant;

use ratatui::style::Style;
use ratatui::text::Span;
use serde_json::{json, Value};

use crate::app::{error_text, Core, TabId};
use crate::keymap::{Command, Ctx, PageKeys};
use crate::model::mission_stall::pilot_refusal_text;
use crate::model::spec_text::spec_text;
use crate::model::swarm_stop::{verdict, Sent, SwarmSlot, SwarmView, Verdict};
use crate::overlay::{Overlay, OverlayResult, Ret};
use crate::poll::ResourceId;
use crate::rest::RestError;
use crate::toast::ToastKind;
use crate::ui::widgets::{kv, kv_text};
use crate::worker::{Purpose, Reply, Request, Route};

use super::autonomy::LABEL;
use super::command::COMMAND_PATH;
use super::pilot::Row;

const ROUTE: Route = Route::tab(TabId::Vehicle);
/// Reply tags; `data` is the press the request belongs to.
const STOP_TAG: &str = "swarm_stop";
const PAUSE_TAG: &str = "swarm_pause";
const RESUME_TAG: &str = "swarm_resume";
const HAND_BACK_TAG: &str = "swarm_hand_back";

/// The last stop sent from here.
struct Run {
    /// Which press this is, so an answer to an earlier one is dropped.
    press: u64,
    sent_at: Instant,
    /// The slots it was sent to.
    slots: Vec<SwarmSlot>,
    latch: Sent,
    pause: Sent,
    epoch: Option<u64>,
    /// Whether this node's radio sent it to the fleet; `None` until it answers.
    on_air: Option<bool>,
}

/// The swarm this node is in and the last stop sent from here.
#[derive(Default)]
pub(super) struct SwarmPanel {
    view: Option<SwarmView>,
    read_at: Option<Instant>,
    run: Option<Run>,
    presses: u64,
}

impl SwarmPanel {
    /// The keys that answer now.
    pub(super) fn ctx(&self) -> Vec<Ctx> {
        let mut ctx = Vec::new();
        if self.shown() {
            ctx.push(Ctx::Page(PageKeys::Swarm));
        }
        if self.stop_in_force() {
            ctx.push(Ctx::Page(PageKeys::SwarmStopped));
        }
        ctx
    }

    fn shown(&self) -> bool {
        self.run.is_some() || self.view.as_ref().is_some_and(SwarmView::in_swarm)
    }

    /// Whether a stop was sent from here or is held by this node.
    fn stop_in_force(&self) -> bool {
        self.run.is_some() || self.view.as_ref().is_some_and(|v| v.held.is_some())
    }

    /// The neighbour table was read. A failed read keeps the last one, whose
    /// readings age out on their own.
    pub(super) fn on_read(&mut self, core: &Core) {
        let slot = core.slot(&ResourceId::SwarmNeighbors);
        if let Some(v) = slot
            .filter(|s| s.error.is_none())
            .and_then(|s| s.value.as_ref())
        {
            self.view = SwarmView::from_value(v);
            self.read_at = Some(core.now);
        }
    }

    /// Answer a swarm key; `None` for any other command.
    pub(super) fn on_command(&mut self, core: &mut Core, cmd: Command) -> Option<bool> {
        match cmd {
            Command::SwarmStop if self.shown() => self.stop(core),
            Command::SwarmResume if self.stop_in_force() => core.open(Overlay::confirm(
                Ret::new(ROUTE, RESUME_TAG),
                "Resume the swarm?",
                vec![
                    "The swarm may move every drone again.".into(),
                    "This clears the stop and hands this drone back.".into(),
                ],
            )),
            Command::SwarmStop | Command::SwarmResume => return Some(false),
            _ => return None,
        }
        Some(true)
    }

    fn stop(&mut self, core: &mut Core) {
        self.presses += 1;
        let slots = self
            .view
            .as_ref()
            .map_or_else(Vec::new, |v| v.slots.clone());
        let own = slots.iter().any(|s| s.own);
        core.submit(request(
            "/api/swarm/stop",
            STOP_TAG,
            self.presses,
            json!({}),
        ));
        if own {
            let body = json!({ "cmd": "pausemission" });
            core.submit(request(COMMAND_PATH, PAUSE_TAG, self.presses, body));
        }
        self.run = Some(Run {
            press: self.presses,
            sent_at: core.now,
            slots,
            latch: Sent::Waiting,
            pause: if own { Sent::Waiting } else { Sent::No },
            epoch: None,
            on_air: None,
        });
    }

    /// The operator answered the resume question.
    pub(super) fn on_overlay(&mut self, core: &mut Core, ret: &Ret, result: &OverlayResult) {
        if ret.tag == RESUME_TAG && *result == OverlayResult::Confirmed {
            let path = "/api/swarm/resume";
            core.submit(request(path, RESUME_TAG, self.presses, json!({})));
        }
    }

    /// Take the reply to a swarm request; `false` for any other.
    pub(super) fn on_reply(&mut self, core: &mut Core, reply: &Reply) -> bool {
        let Purpose::Page { tag, data } = &reply.purpose else {
            return false;
        };
        match *tag {
            STOP_TAG => self.stop_answered(core, data, &reply.result),
            PAUSE_TAG => {
                if let Some(run) = self.run_of(data) {
                    run.pause = refusal(&reply.result).map_or(Sent::Ok, Sent::Failed);
                }
            }
            RESUME_TAG => match &reply.result {
                Ok(_) => {
                    // A stop pressed after the question was answered stands.
                    if data.as_u64() != Some(self.presses) {
                        return true;
                    }
                    self.run = None;
                    let body = json!({ "cmd": "swarmresume" });
                    core.submit(request(COMMAND_PATH, HAND_BACK_TAG, self.presses, body));
                    core.fetch_now(ResourceId::SwarmNeighbors);
                }
                Err(e) => core.toast_error("The stop is still in force", e),
            },
            HAND_BACK_TAG => match refusal(&reply.result) {
                None => core.toast(
                    ToastKind::Success,
                    "Swarm resumed. This drone is handed back.",
                ),
                Some(why) => core.toast(
                    ToastKind::Error,
                    format!("Swarm resumed, but this drone was not handed back: {why}"),
                ),
            },
            _ => return false,
        }
        true
    }

    /// The running stop, when `data` names its press.
    fn run_of(&mut self, data: &Value) -> Option<&mut Run> {
        self.run.as_mut().filter(|r| data.as_u64() == Some(r.press))
    }

    fn stop_answered(&mut self, core: &mut Core, data: &Value, result: &Result<Value, RestError>) {
        let Some(run) = self.run_of(data) else {
            return;
        };
        let answer = |v: &Value| {
            let ok = v.get("ok").and_then(Value::as_bool) == Some(true);
            let on_air = v.get("on_air").and_then(Value::as_bool) == Some(true);
            v.get("epoch")
                .and_then(Value::as_u64)
                .filter(|_| ok)
                .map(|epoch| (epoch, on_air))
        };
        match result {
            Err(e) => {
                run.latch = Sent::Failed(error_text(e));
                run.on_air = Some(false);
                core.toast_error("Stop swarm", e);
            }
            Ok(v) => match answer(v) {
                Some((epoch, on_air)) => {
                    run.latch = Sent::Ok;
                    run.epoch = Some(epoch);
                    run.on_air = Some(on_air);
                }
                None => {
                    let why = spec_text("refusal.no_response", &[]);
                    core.toast(ToastKind::Error, format!("Stop swarm: {why}"));
                    run.latch = Sent::Failed(why);
                    run.on_air = Some(false);
                }
            },
        }
        core.fetch_now(ResourceId::SwarmNeighbors);
    }

    /// One verdict per slot: of the stop sent from here, else of the one this
    /// node holds.
    fn verdicts(&self, now: Instant) -> Vec<(u64, bool, Verdict)> {
        let view = self.view.as_ref();
        let heard: &[SwarmSlot] = view.map_or(&[][..], |v| v.slots.as_slice());
        let since = |at: Instant| now.saturating_duration_since(at).as_millis() as u64;
        let read_ms = self.read_at.map_or(u64::MAX, since);
        let run = self.run.as_ref();
        let epoch = run.map_or(view.and_then(|v| v.held), |r| r.epoch);
        let elapsed_ms = run.map_or(u64::MAX, |r| since(r.sent_at));
        run.map_or(heard, |r| r.slots.as_slice())
            .iter()
            .map(|s| {
                let reading = heard
                    .iter()
                    .find(|h| h.slot == s.slot)
                    .and_then(|h| h.reading)
                    .map(|mut r| {
                        r.age_ms = r.age_ms.saturating_add(read_ms);
                        r
                    });
                // Only this node's own agent was asked from here.
                let (latch, pause) = match run.filter(|_| s.own) {
                    Some(r) => (&r.latch, &r.pause),
                    None => (&Sent::No, &Sent::No),
                };
                let verdict = verdict(epoch, latch, pause, reading.as_ref(), elapsed_ms);
                (s.slot, s.own, verdict)
            })
            .collect()
    }

    /// The swarm's rows in the Pilot block: the keys, and while a stop is in
    /// force how many slots confirm it, which do not, and a line per slot. The
    /// slot lines give way first on a short terminal.
    pub(super) fn rows(&self, core: &Core) -> Vec<Row> {
        let t = &core.theme;
        if !self.shown() {
            return Vec::new();
        }
        let warning = Style::default().fg(t.warning());
        if !self.stop_in_force() {
            return vec![(kv_text(t, "Swarm", LABEL, "S Stop swarm"), true)];
        }
        let verdicts = self.verdicts(core.now);
        let confirmed = |v: &Verdict| *v == Verdict::Confirmed;
        let done = verdicts.iter().filter(|(_, _, v)| confirmed(v)).count();
        let total = verdicts.len();
        let summary = format!("{done} of {total} slots confirmed stopped");
        let style = if done == total {
            Style::default().fg(t.success())
        } else {
            Style::default().fg(t.error())
        };
        let mut out = vec![(kv(t, "Swarm", LABEL, Span::styled(summary, style)), true)];
        let open: Vec<String> = verdicts
            .iter()
            .filter(|(_, _, v)| matches!(v, Verdict::NotConfirmed(_)))
            .map(|(slot, _, _)| slot.to_string())
            .collect();
        if !open.is_empty() {
            let text = format!("Not confirmed: {}", open.join(", "));
            out.push((kv(t, "", LABEL, Span::styled(text, style)), true));
        }
        if self.run.as_ref().and_then(|r| r.on_air) == Some(false) {
            let text = "Not sent on the swarm radio".to_string();
            out.push((kv(t, "", LABEL, Span::styled(text, warning)), true));
        }
        let keys = "S Stop swarm · R Resume swarm";
        out.push((kv_text(t, "", LABEL, keys), true));
        for (slot, own, verdict) in verdicts {
            let (word, style, why) = match verdict {
                Verdict::Confirmed => ("Confirmed", Style::default().fg(t.success()), None),
                Verdict::Waiting => ("Checking", t.dim(), None),
                Verdict::NotConfirmed(r) => {
                    let style = Style::default().fg(t.error());
                    ("Not confirmed", style, Some(r.text()))
                }
            };
            let name = format!("Slot {slot}");
            let word = if own {
                format!("{word} · this drone")
            } else {
                word.to_string()
            };
            out.push((kv(t, &name, LABEL, Span::styled(word, style)), false));
            if let Some(why) = why {
                out.push((kv(t, "", LABEL, Span::styled(why, t.dim())), false));
            }
        }
        out
    }
}

fn request(path: &str, tag: &'static str, press: u64, body: Value) -> Request {
    let data = json!(press);
    Request::new("POST", path, ROUTE, Purpose::Page { tag, data }).body(body)
}

/// Why a flight command was not taken, or `None` when the pilot, or the flight
/// controller, took it.
fn refusal(result: &Result<Value, RestError>) -> Option<String> {
    let v = match result {
        Ok(v) => v,
        Err(e) => return Some(error_text(e)),
    };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    if text(v, "via").as_deref() == Some("pilot") {
        if text(v, "status").as_deref() == Some("ok") {
            return None;
        }
        let why = text(v, "message").map(|m| pilot_refusal_text(&m));
        return Some(why.unwrap_or_else(|| spec_text("refusal.none", &[])));
    }
    let ack = v.get("ack").unwrap_or(&Value::Null);
    if ack.get("accepted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let why = text(ack, "statustext").or_else(|| text(ack, "result_name"));
    Some(why.unwrap_or_else(|| spec_text("refusal.no_response", &[])))
}

#[cfg(test)]
mod tests;
