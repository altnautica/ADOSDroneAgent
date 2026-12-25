//! `POST /api/v1/setup/apply`: several settings sections in one request.
//!
//! The sections run in a fixed order, the ones that can be undone first and the
//! radio last of those, so another section's refusal never moves the link. The
//! Wi-Fi join and the display install cannot be undone and come after. The
//! first refusal stops the batch and undoes what ran: the config leaves as they
//! read before, the board override and the live radio. What could not be put
//! back is named. The restart a profile change needs is dispatched only once
//! everything is in.
//!
//! The armed interlock in front refuses the sections that drop a link while the
//! vehicle is armed; `force`, in the body or the query, is its override.

mod sections;
mod wfb;

use std::collections::BTreeMap;

use ados_control_core::probe::offload;
use ados_control_core::routes::detail;
use ados_control_core::state::AppState;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::Response;
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use self::sections::{
    AdvancedApplyRequest, NetworkApplyRequest, RegulatoryApplyRequest, UiApplyRequest,
};
use self::wfb::WfbApplyRequest;
use super::display::{self, DisplayInstallRequest, StartError};
use super::model::SetupActionResult;
use super::profile::{self, ProfileChoiceRequest};
use super::Config;
use crate::armed_guard::{query_forces, ArmedGuardState};
use crate::front::FrontState;
use crate::routes::config_rw::{write_leaves, Leaf};

/// The sections to apply; an absent one is not touched.
#[derive(Clone, Default, Deserialize, JsonSchema)]
pub struct ApplyRequest {
    #[serde(default)]
    pub profile: Option<ProfileChoiceRequest>,
    #[serde(default)]
    pub network: Option<NetworkApplyRequest>,
    #[serde(default)]
    pub ui: Option<UiApplyRequest>,
    #[serde(default)]
    pub wfb: Option<WfbApplyRequest>,
    #[serde(default)]
    pub regulatory: Option<RegulatoryApplyRequest>,
    #[serde(default)]
    pub display: Option<DisplayInstallRequest>,
    #[serde(default)]
    pub advanced: Option<AdvancedApplyRequest>,
    /// Apply although the vehicle is armed.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApplyResultSection {
    pub ok: bool,
    pub message: String,
    pub data: Map<String, Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApplyResponse {
    /// Every section asked for was applied.
    pub overall: bool,
    pub sections: BTreeMap<String, ApplyResultSection>,
    /// The sections undone because a later one was refused, newest first.
    pub rolled_back: Vec<String>,
    /// The sections still changed, and why.
    pub rollback_failed: BTreeMap<String, String>,
}

/// The order the sections run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Profile,
    Network,
    Ui,
    Regulatory,
    Advanced,
    Wfb,
    Wifi,
    Display,
}

impl Section {
    const ORDER: [Self; 8] = [
        Self::Profile,
        Self::Network,
        Self::Ui,
        Self::Regulatory,
        Self::Advanced,
        Self::Wfb,
        Self::Wifi,
        Self::Display,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Network => "network",
            Self::Ui => "ui",
            Self::Regulatory => "regulatory",
            Self::Advanced => "advanced",
            Self::Wfb => "wfb",
            Self::Wifi => "wifi",
            Self::Display => "display",
        }
    }

    /// The config leaves it writes, which undoing it puts back. `None` for one
    /// that cannot be undone.
    fn leaves(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Profile => Some(&[profile::PROFILE, profile::ROLE, profile::ARBITRATION]),
            Self::Network => Some(&["network.hotspot.enabled"]),
            Self::Ui => Some(&["ui.theme"]),
            Self::Regulatory => Some(&[
                "network.regulatory.mode",
                "network.regulatory.region",
                "network.regulatory.ack_operator",
                "network.regulatory.ack_at",
            ]),
            Self::Advanced => Some(&["logging.level"]),
            Self::Wfb => Some(&[
                "video.wfb.channel",
                "video.wfb.tx_power_dbm",
                "video.wfb.mcs_index",
                "video.wfb.topology",
            ]),
            Self::Wifi | Self::Display => None,
        }
    }
}

/// A section that ran, and what undoing it takes.
struct Applied {
    section: Section,
    /// Its leaves as the file had them; `None` where it did not set one.
    leaves: Vec<Leaf>,
    board_override: Option<String>,
    radio: Option<wfb::Undo>,
}

/// The state before a section runs.
struct Before {
    config: Config,
    applied: Applied,
}

fn before(state: &AppState, section: Section) -> Before {
    let on_disk = ados_config::schema::read_document(&state.paths.config)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    // A leaf the file does not set is put back by removing it, rather than by
    // pinning today's default.
    let leaf = |key: &&'static str| {
        let set = key
            .split('.')
            .try_fold(&on_disk, |node, part| node.get(part));
        (*key, set.cloned())
    };
    Before {
        config: Config::read(&state.paths.config),
        applied: Applied {
            section,
            leaves: section.leaves().unwrap_or(&[]).iter().map(leaf).collect(),
            board_override: (section == Section::Advanced)
                .then(|| sections::read_board_override(&state.paths.etc_dir)),
            radio: None,
        },
    }
}

/// `POST /api/v1/setup/apply`.
#[allow(clippy::result_large_err)]
pub async fn apply(
    State(front): State<FrontState>,
    uri: Uri,
    Json(request): Json<ApplyRequest>,
) -> Result<Json<ApplyResponse>, Response> {
    let state = &front.app;
    if let Some(display) = &request.display {
        if let Some(reason) = display.refusal(state).await {
            return Err(detail(StatusCode::UNPROCESSABLE_ENTITY, reason));
        }
    }
    let force = request.force || query_forces(uri.query());
    let guard = ArmedGuardState {
        app: front.app.clone(),
        vehicle: front.vehicle_armed.clone(),
    };
    let mut response = ApplyResponse {
        overall: true,
        sections: BTreeMap::new(),
        rolled_back: Vec::new(),
        rollback_failed: BTreeMap::new(),
    };
    let mut done: Vec<Applied> = Vec::new();
    let mut pending = None;
    for section in Section::ORDER {
        if !wants(&request, section) {
            continue;
        }
        let app = state.clone();
        let Some(mut before) = offload(move || before(&app, section)).await else {
            return Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the settings could not be read",
            ));
        };
        let config = &before.config;
        let paths = &state.paths;
        let result = match section {
            Section::Profile => {
                let choice = request.profile.clone();
                let (result, needs) = match &choice {
                    Some(choice) => profile::choose(state, choice).await,
                    None => continue,
                };
                pending = needs.filter(|_| choice.is_some_and(|c| c.auto_restart));
                result
            }
            Section::Network => {
                sections::network(paths, config, &request.network.clone().unwrap_or_default()).await
            }
            Section::Ui => {
                sections::ui(paths, config, &request.ui.clone().unwrap_or_default()).await
            }
            Section::Regulatory => {
                let request = request.regulatory.clone().unwrap_or_default();
                sections::regulatory(paths, config, &request).await
            }
            Section::Advanced => {
                let request = request.advanced.clone().unwrap_or_default();
                sections::advanced(paths, config, &request).await
            }
            Section::Wfb => {
                let request = request.wfb.clone().unwrap_or_default();
                let (result, undo) = wfb::apply(&guard, config, &request, force).await;
                before.applied.radio = undo;
                result
            }
            Section::Wifi => {
                sections::join_wifi(state, &request.network.clone().unwrap_or_default()).await
            }
            Section::Display => match &request.display {
                Some(display) => install_display(state, display).await,
                None => continue,
            },
        };
        let ok = result.ok;
        response.sections.insert(
            section.name().to_string(),
            ApplyResultSection {
                ok,
                message: result.message,
                data: result.data,
            },
        );
        // The radio may have taken part of a section that failed.
        if ok || before.applied.radio.is_some() {
            done.push(before.applied);
        }
        if !ok {
            response.overall = false;
            (response.rolled_back, response.rollback_failed) = roll_back(&guard, done, force).await;
            return Ok(Json(response));
        }
    }
    if let (Some(pending), Some(section)) = (pending, response.sections.get_mut("profile")) {
        let mut result = SetupActionResult {
            ok: section.ok,
            message: std::mem::take(&mut section.message),
            data: std::mem::take(&mut section.data),
        };
        profile::dispatch(pending, &mut result).await;
        (section.message, section.data) = (result.message, result.data);
    }
    Ok(Json(response))
}

fn wants(request: &ApplyRequest, section: Section) -> bool {
    match section {
        Section::Profile => request.profile.is_some(),
        Section::Network => request.network.is_some(),
        Section::Ui => request.ui.is_some(),
        Section::Regulatory => request.regulatory.is_some(),
        Section::Advanced => request.advanced.is_some(),
        Section::Wfb => request.wfb.is_some(),
        Section::Wifi => request
            .network
            .as_ref()
            .is_some_and(|n| n.wifi_ssid.is_some()),
        Section::Display => request.display.is_some(),
    }
}

async fn install_display(state: &AppState, request: &DisplayInstallRequest) -> SetupActionResult {
    let id = request.display_id.as_str();
    match display::start(state, request).await {
        Ok(_) if id == "none" => {
            SetupActionResult::ok("Display step skipped.").with("display_id", id)
        }
        Ok(job) => SetupActionResult::ok(format!("Display install queued ({id})."))
            .with("job_id", job.job_id)
            .with("display_id", id),
        Err(StartError::Missing) => SetupActionResult::refused("display_id is required"),
        Err(StartError::Marker(e)) => {
            SetupActionResult::refused(format!("Cannot write display marker: {e}"))
        }
        Err(StartError::Job(e)) => SetupActionResult::refused(e.to_string()),
    }
}

/// Undo the sections that ran: their config leaves in one write, then the live
/// radio, which is judged against the restored config. The sections undone,
/// newest first, and the ones still changed.
async fn roll_back(
    guard: &ArmedGuardState,
    done: Vec<Applied>,
    force: bool,
) -> (Vec<String>, BTreeMap<String, String>) {
    let paths = &guard.app.paths;
    let undoable: Vec<Applied> = done
        .into_iter()
        .filter(|a| a.section.leaves().is_some())
        .collect();
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    let leaves: Vec<Leaf> = undoable.iter().flat_map(|a| a.leaves.clone()).collect();
    if let Err(reason) = write_leaves(&paths.config, leaves).await {
        for applied in &undoable {
            let reason = format!("config not restored: {reason}");
            failed.insert(applied.section.name().into(), reason);
        }
    }
    let names: Vec<&str> = undoable.iter().map(|a| a.section.name()).collect();
    for applied in undoable {
        let name = applied.section.name();
        if let Some(board) = applied.board_override {
            if let Err(e) = sections::write_board_override(&paths.etc_dir, &board) {
                failed.insert(name.into(), format!("board override not restored: {e}"));
            }
        }
        if let Some(radio) = applied.radio {
            if let Some(problem) = wfb::restore(guard, radio, force).await {
                failed.insert(name.into(), problem);
            }
        }
    }
    if !failed.is_empty() {
        tracing::warn!(sections = %json!(failed), "settings not all rolled back");
    }
    let undone = names
        .into_iter()
        .rev()
        .filter(|name| !failed.contains_key(*name))
        .map(str::to_string)
        .collect();
    (undone, failed)
}

#[cfg(test)]
mod tests;
