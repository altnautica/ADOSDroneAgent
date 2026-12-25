//! Settings page: VIDEO & VISION › Recording. Starts and stops this node's own
//! recorder (`POST /api/video/record/{start,stop}`), with its live state from
//! `GET /api/video`.

use ratatui::layout::Rect;
use ratatui::Frame;
use serde_json::Value;

use super::kit::{self, detail_text};
use crate::app::{Core, FrameOut, Hit};
use crate::keymap::Command;
use crate::poll::{ResourceId, Sub};
use crate::settings::page::{Bespoke, BespokeId};
use crate::settings::rows_view::{self, info, Item, RowsState};
use crate::toast::ToastKind;
use crate::worker::{Purpose, Reply, Request, Route};

const ROUTE: Route = Route::page("recording");
const TOGGLE: &str = "toggle";

#[derive(Default)]
pub struct Page {
    rows: RowsState,
    busy: bool,
}

/// Whether the node is recording; `None` when it did not say.
fn recording(status: Option<&Value>) -> Option<bool> {
    status?.get("recording")?.as_bool()
}

/// The recorder's state in words. A recording that is wanted but writes nothing
/// (the stream is away, or the disk is full) says so.
fn state_text(status: Option<&Value>) -> &'static str {
    let capturing = status.and_then(|s| s.get("capturing")?.as_bool());
    match (recording(status), capturing) {
        (Some(true), Some(false)) => "recording, waiting for video or free space",
        (Some(true), _) => "recording",
        (Some(false), _) => "not recording",
        (None, _) => "not reported",
    }
}

impl Page {
    fn items(&self, core: &Core) -> Vec<Item> {
        let mut items = vec![Item::Header("Video recording".into())];
        if let Some(note) = kit::resource_note(core, &ResourceId::VideoStatus, "the recorder") {
            items.push(note);
            return items;
        }
        let status = core.value(&ResourceId::VideoStatus);
        let active = recording(status);
        items.push(info(core, "State", state_text(status)));
        if let Some(file) = kit::text(status, "recording_filename") {
            items.push(info(core, "File", file));
        }
        if self.busy {
            items.push(rows_view::note(
                core,
                format!("{} Working…", core.sym.spinner_frame(core.frame as usize)),
                false,
            ));
        } else if let Some(active) = active {
            let label = if active {
                "Stop recording"
            } else {
                "Start recording"
            };
            items.push(kit::action(core, TOGGLE, label, "Enter"));
        }
        items
    }

    fn toggle(&mut self, core: &mut Core) {
        let Some(active) = recording(core.value(&ResourceId::VideoStatus)) else {
            return;
        };
        let (path, tag) = if active {
            ("/api/video/record/stop", "stop")
        } else {
            ("/api/video/record/start", "start")
        };
        self.busy = true;
        core.submit(Request::new(
            "POST",
            path,
            ROUTE,
            Purpose::Page {
                tag,
                data: Value::Null,
            },
        ));
    }
}

/// What the operator is told when a start or stop succeeded.
fn done_text(tag: &str, body: &Value) -> String {
    let file = kit::text(Some(body), "filename").unwrap_or("the video");
    if tag == "start" {
        return format!("Recording to {file}.");
    }
    match body.get("duration_seconds").and_then(Value::as_f64) {
        Some(s) => format!("Saved {file} ({s:.0} s)."),
        None => format!("Saved {file}."),
    }
}

impl Bespoke for Page {
    fn subs(&self, _core: &Core) -> Vec<Sub> {
        vec![Sub::every_ms(ResourceId::VideoStatus, "/api/video", 2000)]
    }

    fn on_command(&mut self, core: &mut Core, cmd: Command) -> bool {
        let items = self.items(core);
        if kit::nav(&mut self.rows, &items, cmd) {
            return true;
        }
        match cmd {
            Command::Activate => {
                if self.rows.focused_key(&items) == Some(TOGGLE) {
                    self.toggle(core);
                }
                true
            }
            Command::Left | Command::Right => true,
            _ => false,
        }
    }

    fn on_reply(&mut self, core: &mut Core, reply: Reply) {
        let Purpose::Page { tag, .. } = &reply.purpose else {
            return;
        };
        self.busy = false;
        match &reply.result {
            Ok(body) => core.toast(ToastKind::Success, done_text(tag, body)),
            Err(e) => core.toast(
                ToastKind::Error,
                format!("Could not {tag} recording: {}", detail_text(e)),
            ),
        }
        core.fetch_now(ResourceId::VideoStatus);
    }

    fn on_click(&mut self, core: &mut Core, hit: &Hit) {
        let items = self.items(core);
        kit::click(&mut self.rows, &items, hit);
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, out: &mut FrameOut) {
        let items = self.items(core);
        let prefix = kit::prefix(BespokeId::Recording.id());
        rows_view::render(f, area, core, &items, &mut self.rows, &prefix, true, out);
    }

    fn context_line(&self, _core: &Core) -> Option<String> {
        Some("Records this node's live video to its own storage.".into())
    }

    fn animating(&self, _core: &Core) -> bool {
        self.busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::test_app;
    use serde_json::json;

    fn keys(core: &Core) -> Vec<String> {
        Page::default()
            .items(core)
            .iter()
            .filter_map(|i| match i {
                Item::Entry { key, line } => Some(format!("{key}|{}", line.to_string().trim())),
                _ => None,
            })
            .collect()
    }

    /// The control offers the action the reported state allows, and none while
    /// the node does not say whether it is recording.
    #[test]
    fn the_control_follows_the_reported_state() {
        let mut app = test_app();
        let mut put = |v| kit::put(&mut app.core, ResourceId::VideoStatus, v);
        put(json!({"recording": false, "recording_filename": null}));
        assert_eq!(keys(&app.core), ["toggle|[ Start recording ]  Enter"]);
        kit::put(
            &mut app.core,
            ResourceId::VideoStatus,
            json!({"recording": true, "recording_filename": "a.mp4"}),
        );
        assert_eq!(keys(&app.core), ["toggle|[ Stop recording ]  Enter"]);
        kit::put(
            &mut app.core,
            ResourceId::VideoStatus,
            json!({"recording": null}),
        );
        assert!(keys(&app.core).is_empty());
    }

    #[test]
    fn a_recording_that_writes_nothing_says_it_is_waiting() {
        let text = |body: Value| state_text(Some(&body));
        assert_eq!(
            text(json!({"recording": true, "capturing": true})),
            "recording"
        );
        assert_eq!(
            text(json!({"recording": true, "capturing": false})),
            "recording, waiting for video or free space"
        );
        assert_eq!(
            text(json!({"recording": false, "capturing": false})),
            "not recording"
        );
        assert_eq!(state_text(None), "not reported");
    }

    #[test]
    fn a_finished_recording_names_its_file() {
        let body = json!({"filename": "a.mp4", "duration_seconds": 61.4});
        assert_eq!(done_text("stop", &body), "Saved a.mp4 (61 s).");
        assert_eq!(done_text("start", &body), "Recording to a.mp4.");
    }
}
