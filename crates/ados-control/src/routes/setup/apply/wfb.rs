//! The radio section. Channel and TX power go to the running radio, through the
//! same writes the radio routes make; the modulation and the adapter's power
//! topology are config only and wait for a restart.
//!
//! What the radio took is recorded with what it was before, so a batch that
//! fails later can put it back.

use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ados_control_core::state::AppState;
use ados_protocol::paths::{RADIO_CMD_SOCK, WFB_CMD_SOCK};
use axum::response::{IntoResponse, Response};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::armed_guard::{armed_refusal, refuses_now, ArmedGuardState};
use crate::routes::config_rw::{write_leaves, Leaf};
use crate::routes::setup::model::SetupActionResult;
use crate::routes::setup::Config;
use crate::routes::wfb::get_wfb_status;
use crate::routes::wfb_write::{set_wfb_channel_at, set_wfb_tx_power_at};

/// A hop counts down 3 s and retunes, and the radio takes the next request only
/// after it.
const HOP_SETTLE: Duration = Duration::from_secs(4);

/// The radio took a request and stayed silent, so it may still act on it.
const UNANSWERED: u16 = 504;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum Topology {
    HostVbus,
    PoweredHub,
    #[serde(rename = "external_5v")]
    External5v,
}

impl Topology {
    fn as_str(self) -> &'static str {
        match self {
            Self::HostVbus => "host_vbus",
            Self::PoweredHub => "powered_hub",
            Self::External5v => "external_5v",
        }
    }
}

/// The radio settings to change; an absent one is left as it is.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct WfbApplyRequest {
    #[serde(default)]
    pub channel: Option<i64>,
    #[serde(default)]
    pub tx_power_dbm: Option<i64>,
    #[serde(default)]
    pub mcs_index: Option<i64>,
    #[serde(default)]
    pub topology: Option<Topology>,
}

/// A setting the running radio takes, in the order they are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Live {
    Channel,
    TxPower,
}

impl Live {
    const ALL: [Self; 2] = [Self::Channel, Self::TxPower];

    fn field(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::TxPower => "tx_power_dbm",
        }
    }

    fn configured(self, config: &Config) -> i64 {
        config.int(&format!("/video/wfb/{}", self.field()))
    }

    /// Accepted, or not answered: either way the radio may have changed.
    fn may_have_landed(self, status: u16) -> bool {
        self.accepted(status) || status == UNANSWERED
    }

    fn accepted(self, status: u16) -> bool {
        status
            == match self {
                Self::Channel => 202,
                Self::TxPower => 200,
            }
    }
}

/// The running radio, reached through its command sockets.
struct Radio {
    hop: PathBuf,
    settings: PathBuf,
    config: PathBuf,
}

impl Radio {
    fn of(state: &AppState) -> Self {
        Self {
            hop: state.paths.run_dir.join(RADIO_CMD_SOCK),
            settings: state.paths.run_dir.join(WFB_CMD_SOCK),
            config: state.paths.config.clone(),
        }
    }

    /// Set one value; the radio route's own status and body.
    async fn set(&self, setting: Live, value: i64) -> (u16, Value) {
        let answer = match setting {
            Live::Channel => set_wfb_channel_at(&self.hop, value).await.into_response(),
            Live::TxPower => set_wfb_tx_power_at(&self.settings, &self.config, value)
                .await
                .into_response(),
        };
        read(answer).await
    }
}

async fn read(answer: Response) -> (u16, Value) {
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), 64 * 1024).await;
    let body = body
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    (status, body)
}

/// One live change the radio took or may have taken, and its old value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Changed {
    setting: Live,
    previous: i64,
}

/// What undoing the section's live part takes.
#[derive(Debug, Clone)]
pub struct Undo {
    changed: Vec<Changed>,
    at: Instant,
}

/// Apply the section. The live changes it made are returned whether or not it
/// succeeded.
pub async fn apply(
    guard: &ArmedGuardState,
    config: &Config,
    request: &WfbApplyRequest,
    force: bool,
) -> (SetupActionResult, Option<Undo>) {
    // The config-only leaves are judged before the radio is touched.
    let mut leaves: Vec<Leaf> = Vec::new();
    if let Some(mcs) = request.mcs_index {
        if !(0..=7).contains(&mcs) {
            let message = format!("mcs_index must be 0..7, got {mcs}");
            return (SetupActionResult::refused(message), None);
        }
        if config.int("/video/wfb/mcs_index") != mcs {
            leaves.push(("video.wfb.mcs_index", Some(json!(mcs))));
        }
    }
    if let Some(topology) = request.topology.map(Topology::as_str) {
        if config.text("/video/wfb/topology") != topology {
            leaves.push(("video.wfb.topology", Some(json!(topology))));
        }
    }
    let wanted: Vec<(Live, i64)> = Live::ALL
        .into_iter()
        .filter_map(|setting| {
            let value = match setting {
                Live::Channel => request.channel,
                Live::TxPower => request.tx_power_dbm,
            }?;
            (value != setting.configured(config)).then_some((setting, value))
        })
        .collect();

    let mut previous = Map::new();
    for (setting, _) in &wanted {
        let mut value = setting.configured(config);
        if *setting == Live::Channel {
            // A hop leaves the configured channel behind.
            value = operating_channel(&guard.app).await.unwrap_or(value);
        }
        previous.insert(setting.field().into(), json!(value));
    }
    let radio = Radio::of(&guard.app);
    let set = |setting, value| {
        let radio = &radio;
        async move {
            // The vehicle may have been armed since the request was let in.
            if !force && refuses_now(guard) {
                return read(armed_refusal()).await;
            }
            radio.set(setting, value).await
        }
    };
    let (live, refused) = drive(&wanted, &previous, set).await;
    let mut result = live.result(refused);
    if !result.ok {
        return (result, live.undo());
    }
    let restart = !leaves.is_empty();
    let mut fields: Vec<String> = live.applied.clone();
    fields.extend(leaves.iter().filter_map(|(key, _)| {
        let name = key.rsplit('.').next()?;
        Some(name.to_string())
    }));
    if let Err(reason) = write_leaves(&guard.app.paths.config, leaves).await {
        result.ok = false;
        result.message = format!("WFB settings not saved: {reason}");
        return (result, live.undo());
    }
    result.message = if fields.is_empty() {
        "No WFB changes detected.".to_string()
    } else {
        format!("WFB updated ({}).", fields.join(", "))
    };
    result
        .data
        .insert("changed".into(), json!(!fields.is_empty()));
    result.data.insert("fields".into(), json!(fields));
    if restart {
        result.data.insert("restart_required".into(), json!(true));
    }
    (result, live.undo())
}

/// How the live part went.
struct LiveOutcome {
    /// Each request's answer, by field: `{status, body}`.
    native: Map<String, Value>,
    previous: Map<String, Value>,
    applied: Vec<String>,
    changed: Vec<Changed>,
}

impl LiveOutcome {
    fn result(&self, refused: Option<String>) -> SetupActionResult {
        let mut result = match refused {
            Some(message) => SetupActionResult::refused(message),
            None => SetupActionResult::ok(""),
        };
        if !self.previous.is_empty() {
            result = result
                .with("native", self.native.clone())
                .with("previous", self.previous.clone())
                .with("fields", self.applied.clone());
        }
        result
    }

    fn undo(&self) -> Option<Undo> {
        (!self.changed.is_empty()).then(|| Undo {
            changed: self.changed.clone(),
            at: Instant::now(),
        })
    }
}

/// Send each wanted value in turn, stopping at the first one refused.
async fn drive<F, Fut>(
    wanted: &[(Live, i64)],
    previous: &Map<String, Value>,
    set: F,
) -> (LiveOutcome, Option<String>)
where
    F: Fn(Live, i64) -> Fut,
    Fut: Future<Output = (u16, Value)>,
{
    let mut live = LiveOutcome {
        native: Map::new(),
        previous: previous.clone(),
        applied: Vec::new(),
        changed: Vec::new(),
    };
    for (setting, value) in wanted {
        let field = setting.field();
        let (status, body) = set(*setting, *value).await;
        if setting.may_have_landed(status) {
            live.changed.push(Changed {
                setting: *setting,
                previous: previous[field].as_i64().unwrap_or(0),
            });
        }
        let message = format!("WFB {field} refused ({status}): {body}");
        let answer = json!({ "status": status, "body": body });
        live.native.insert(field.into(), answer);
        if !setting.accepted(status) {
            return (live, Some(message));
        }
        live.applied.push(field.into());
    }
    (live, None)
}

/// The channel the radio is on now, when it says.
async fn operating_channel(state: &AppState) -> Option<i64> {
    let status = get_wfb_status(axum::extract::State(state.clone())).await.0;
    status["operating_channel"].as_i64().filter(|c| *c > 0)
}

/// Put the radio back, newest change first. Why it is not back where it was,
/// or `None`.
pub async fn restore(guard: &ArmedGuardState, undo: Undo, force: bool) -> Option<String> {
    if undo.changed.iter().any(|c| c.setting == Live::Channel) {
        tokio::time::sleep(HOP_SETTLE.saturating_sub(undo.at.elapsed())).await;
    }
    let radio = Radio::of(&guard.app);
    let mut problems = Vec::new();
    for change in undo.changed.iter().rev() {
        let (status, answer) = if !force && refuses_now(guard) {
            read(armed_refusal()).await
        } else {
            radio.set(change.setting, change.previous).await
        };
        if !change.setting.accepted(status) {
            let field = change.setting.field();
            problems.push(format!("{field} not restored ({status}): {answer}"));
        }
    }
    (!problems.is_empty()).then(|| problems.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const PREVIOUS: [(&str, i64); 2] = [("channel", 149), ("tx_power_dbm", 5)];

    async fn run(answers: [u16; 2]) -> (LiveOutcome, Option<String>, Vec<Live>) {
        let previous: Map<String, Value> = PREVIOUS
            .into_iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        let asked = Mutex::new(Vec::new());
        let wanted = [(Live::Channel, 157), (Live::TxPower, 8)];
        let (live, refused) = drive(&wanted, &previous, |setting, _| {
            asked.lock().unwrap().push(setting);
            let status = answers[(setting == Live::TxPower) as usize];
            async move { (status, json!({"detail": "x"})) }
        })
        .await;
        (live, refused, asked.into_inner().unwrap())
    }

    #[tokio::test]
    async fn every_accepted_change_can_be_undone() {
        let (live, refused, asked) = run([202, 200]).await;
        assert!(refused.is_none());
        assert_eq!(asked, Live::ALL);
        let undo = live.undo().unwrap();
        assert_eq!(undo.changed[0].previous, 149);
        assert_eq!(undo.changed[1].previous, 5);
        assert_eq!(live.applied, ["channel", "tx_power_dbm"]);
        assert_eq!(live.result(None).data["previous"]["channel"], 149);
    }

    #[tokio::test]
    async fn a_refusal_stops_the_section_and_keeps_what_landed() {
        let (live, refused, asked) = run([202, 400]).await;
        assert!(refused
            .unwrap()
            .starts_with("WFB tx_power_dbm refused (400)"));
        assert_eq!(asked.len(), 2);
        let undo = live.undo().unwrap();
        assert_eq!(undo.changed.len(), 1);
        assert_eq!(undo.changed[0].setting, Live::Channel);

        let (live, refused, asked) = run([409, 200]).await;
        assert!(refused.is_some());
        assert_eq!(asked, [Live::Channel]);
        assert!(live.undo().is_none());
    }

    #[tokio::test]
    async fn a_silent_radio_may_have_hopped() {
        let (live, refused, _) = run([504, 200]).await;
        assert!(refused.is_some());
        assert_eq!(live.undo().unwrap().changed[0].setting, Live::Channel);
    }

    #[tokio::test]
    async fn the_radio_answers_as_its_routes_do() {
        let dir = tempfile::tempdir().unwrap();
        let radio = Radio {
            hop: dir.path().join("absent.sock"),
            settings: dir.path().join("absent.sock"),
            config: dir.path().join("config.yaml"),
        };
        assert_eq!(radio.set(Live::Channel, 157).await.0, 503);
        assert_eq!(radio.set(Live::Channel, 3).await.0, 400);
        assert_eq!(radio.set(Live::TxPower, 0).await.0, 400);
    }
}
