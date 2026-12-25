//! `/api/v1/setup/display/*`: the panels this board can drive, installing one's
//! driver, and starting its touch calibration.

mod install;

use std::collections::BTreeMap;
use std::path::Path;

use ados_control_core::probe::offload;
use ados_control_core::routes::detail;
use ados_control_core::state::AppState;
use ados_protocol::sidecar::write_atomic;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::install::{installs, DisplayJob, NotStarted};
use super::board::Board;
use super::model::SetupActionResult;
use super::now_iso;
use crate::routes::lcd;

/// The choice of no panel.
const NONE: &str = "none";

/// One panel the wizard offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DisplayOption {
    pub id: String,
    pub label: String,
    pub controller: Option<String>,
    pub touch_chip: Option<String>,
    pub resolution: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DisplayOptionsResponse {
    pub board_id: String,
    /// What display.conf holds; null when there is none.
    pub current: Option<BTreeMap<String, String>>,
    pub supported: Vec<DisplayOption>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DisplayInstallRequest {
    /// A panel the board declares, or `none` to skip the step.
    pub display_id: String,
}

fn label(id: &str, controller: &str) -> String {
    match id {
        "waveshare35a" => "Waveshare 3.5\" SPI LCD".into(),
        "waveshare35b" => "Waveshare 3.5\" SPI LCD (B)".into(),
        "waveshare35c" => "Waveshare 3.5\" SPI LCD (C)".into(),
        _ => format!("{id} ({controller})"),
    }
}

fn options(board: &Board) -> Vec<DisplayOption> {
    let mut out: Vec<_> = board
        .displays
        .iter()
        .map(|d| DisplayOption {
            id: d.id.clone(),
            label: label(&d.id, d.controller.as_deref().unwrap_or("")),
            controller: d.controller.clone(),
            touch_chip: d.touch_chip.clone(),
            resolution: d.resolution.clone(),
        })
        .collect();
    out.push(DisplayOption {
        id: NONE.into(),
        label: "Skip / no display attached".into(),
        controller: None,
        touch_chip: None,
        resolution: None,
    });
    out
}

/// `GET /api/v1/setup/display/options`.
pub async fn get_options(State(state): State<AppState>) -> Json<DisplayOptionsResponse> {
    let conf = state.paths.etc_dir.join("display.conf");
    let sidecar = state.board_path.clone();
    let (board, current) = offload(move || (Board::read(&sidecar), lcd::display_conf(&conf)))
        .await
        .unwrap_or_default();
    Json(DisplayOptionsResponse {
        supported: options(&board),
        board_id: board.identity.map(|b| b.name).unwrap_or_default(),
        current,
    })
}

impl DisplayInstallRequest {
    /// Why this board cannot take the request: the id is not one it declares.
    /// An empty id is left to [`start`], which says it is missing.
    pub async fn refusal(&self, state: &AppState) -> Option<String> {
        let id = &self.display_id;
        if id.is_empty() || id == NONE {
            return None;
        }
        let sidecar = state.board_path.clone();
        let board = offload(move || Board::read(&sidecar)).await?;
        let mut supported: Vec<&str> = board.displays.iter().map(|d| d.id.as_str()).collect();
        supported.sort_unstable();
        (!supported.contains(&id.as_str())).then(|| {
            let known = if supported.is_empty() {
                NONE.to_string()
            } else {
                supported.join(", ")
            };
            format!("display_id '{id}' is not a display this board supports (supported: {known})")
        })
    }
}

/// Why a display request was not started.
pub enum StartError {
    Missing,
    /// The skip could not be recorded.
    Marker(String),
    Job(NotStarted),
}

/// Start the install of the chosen panel, or record the skip.
pub async fn start(
    state: &AppState,
    request: &DisplayInstallRequest,
) -> Result<DisplayJob, StartError> {
    match request.display_id.as_str() {
        "" => Err(StartError::Missing),
        NONE => write_skip_marker(&state.paths.etc_dir)
            .map(|()| DisplayJob::skipped())
            .map_err(|e| StartError::Marker(e.to_string())),
        id => installs().start(id).await.map_err(StartError::Job),
    }
}

/// Record in display.conf that the operator wants no panel.
fn write_skip_marker(etc_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(etc_dir)?;
    let body = format!(
        "# Written by the wizard's display step (operator skipped).\n\
         display_id=none\n\
         has_touch=false\n\
         framebuffer_path=\n\
         skipped_at={}\n",
        now_iso()
    );
    write_atomic(&etc_dir.join("display.conf"), body.as_bytes(), 0o644)
}

/// `POST /api/v1/setup/display/install`.
#[allow(clippy::result_large_err)]
pub async fn post_install(
    State(state): State<AppState>,
    Json(request): Json<DisplayInstallRequest>,
) -> Result<Json<DisplayJob>, Response> {
    if let Some(reason) = request.refusal(&state).await {
        return Err(detail(StatusCode::UNPROCESSABLE_ENTITY, reason));
    }
    start(&state, &request)
        .await
        .map(Json)
        .map_err(|e| match e {
            StartError::Missing => detail(StatusCode::BAD_REQUEST, "display_id is required"),
            StartError::Marker(e) => detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Cannot write display.conf: {e}"),
            ),
            StartError::Job(busy @ NotStarted::Busy(_)) => {
                detail(StatusCode::CONFLICT, busy.to_string())
            }
            StartError::Job(none @ NotStarted::NoScript) => {
                detail(StatusCode::INTERNAL_SERVER_ERROR, none.to_string())
            }
        })
}

/// `GET /api/v1/setup/display/job/{job_id}`: polled while the install runs.
#[allow(clippy::result_large_err)]
pub async fn get_job(UrlPath(job_id): UrlPath<String>) -> Result<Json<DisplayJob>, Response> {
    if job_id == "skip" {
        return Ok(Json(DisplayJob::skipped()));
    }
    installs()
        .get(&job_id)
        .map(Json)
        .ok_or_else(|| detail(StatusCode::NOT_FOUND, format!("Unknown job id: {job_id}")))
}

/// `POST /api/v1/setup/display/calibrate/start`: the wizard then runs on the
/// panel itself.
pub async fn calibrate(State(state): State<AppState>) -> Json<SetupActionResult> {
    Json(match lcd::request_calibration(&state.paths.run_dir) {
        Ok(flag) => SetupActionResult::ok(
            "Touch calibration requested. The wizard appears on the panel within a few seconds.",
        )
        .with("flag_path", flag.display().to_string()),
        Err(e) => SetupActionResult::refused(format!("Could not request touch calibration: {e}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::recording_route_tests::state_for_profile;
    use ados_control_core::state::NodePaths;

    fn state() -> (tempfile::TempDir, AppState) {
        let (dir, app) = state_for_profile("ground_station");
        let paths = NodePaths {
            etc_dir: dir.path().join("etc"),
            ..(*app.paths).clone()
        };
        (dir, app.with_node_paths(paths))
    }

    fn request(id: &str) -> Json<DisplayInstallRequest> {
        Json(DisplayInstallRequest {
            display_id: id.into(),
        })
    }

    #[tokio::test]
    async fn a_skip_is_recorded_and_answers_a_finished_job() {
        let (_dir, state) = state();
        let job = post_install(State(state.clone()), request("none")).await;
        assert_eq!(job.unwrap().0.job_id, "skip");
        assert_eq!(
            get_job(UrlPath("skip".into())).await.unwrap().0.exit_code,
            Some(0)
        );
        let options = get_options(State(state)).await.0;
        assert_eq!(options.current.unwrap()["display_id"], "none");
        assert_eq!(options.supported.last().unwrap().id, "none");
    }

    #[tokio::test]
    async fn only_a_panel_the_board_declares_reaches_the_installer() {
        let (_dir, state) = state();
        for (id, status) in [("", 400), ("../../evil", 422), ("waveshare35a", 422)] {
            let out = post_install(State(state.clone()), request(id)).await;
            assert_eq!(out.unwrap_err().status().as_u16(), status, "{id}");
        }
        let unknown = get_job(UrlPath("nope".into())).await.unwrap_err();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_panel_is_offered_under_its_product_name() {
        assert_eq!(label("waveshare35a", "ILI9486"), "Waveshare 3.5\" SPI LCD");
        assert_eq!(label("other", "ST7789V"), "other (ST7789V)");
    }
}
