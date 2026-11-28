//! The vision model cache routes.
//!
//! * `GET /api/vision/models`: the registry (refreshed with ETag
//!   revalidation), the installed models, the operator-uploaded models, the
//!   active detector and the cache use.
//! * `POST /api/vision/models/{model_id}/download`: start downloading the
//!   variant this board runs. `202` with the status URL to poll; `409` while
//!   the same model is downloading, `404` when no variant runs here, `422`
//!   when the variant names no URL. The download outlives the request.
//! * `GET /api/vision/models/{model_id}/status`: whether the model is
//!   installed, and its download progress.
//!
//! Each request resolves the vision config and the board identity live
//! ([`ModelEnv::load`]).

use axum::extract::{FromRef, Path, State};
use axum::http::StatusCode;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;

use ados_control_core::routes::error::ApiError;
use ados_control_core::state::AppState;

use crate::vision_models::{
    active_detector, DownloadStatus, ModelEnv, ModelManager, StartError, VisionModelList,
};

/// The model routes' state: the shared app state plus the model cache.
#[derive(Clone)]
pub struct VisionModelsState {
    pub app: AppState,
    pub models: ModelManager,
}

impl FromRef<VisionModelsState> for AppState {
    fn from_ref(s: &VisionModelsState) -> Self {
        s.app.clone()
    }
}

fn env_of(app: &AppState) -> ModelEnv {
    ModelEnv::load(&app.paths.config, &app.board_path, &app.paths.etc_dir)
}

/// `GET /api/vision/models`.
pub async fn list_models(State(s): State<VisionModelsState>) -> Json<VisionModelList> {
    let env = env_of(&s.app);
    Json(
        s.models
            .list(&env, active_detector(&s.app.paths.config))
            .await,
    )
}

/// A model download that started, fields in sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ModelDownloadStarted {
    pub model_id: String,
    /// Always `started`.
    pub status: &'static str,
    /// Where to poll the download's progress.
    pub status_url: String,
}

/// `POST /api/vision/models/{model_id}/download`.
pub async fn download_model(
    State(s): State<VisionModelsState>,
    Path(model_id): Path<String>,
) -> Result<(StatusCode, Json<ModelDownloadStarted>), ApiError> {
    let env = env_of(&s.app);
    s.models.fetch_registry(&env).await;
    match s.models.start_download(&env, &model_id) {
        Ok(()) => Ok((
            StatusCode::ACCEPTED,
            Json(ModelDownloadStarted {
                status_url: format!("/api/vision/models/{model_id}/status"),
                model_id,
                status: "started",
            }),
        )),
        Err(StartError::AlreadyRunning) => Err(ApiError::detail(
            StatusCode::CONFLICT,
            format!("Model {model_id} is already downloading"),
        )),
        Err(StartError::NoVariant) => Err(ApiError::detail(
            StatusCode::NOT_FOUND,
            format!("No suitable variant found for model: {model_id}"),
        )),
        Err(StartError::NoUrl) => Err(ApiError::detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("No download URL for model variant: {model_id}"),
        )),
    }
}

/// Whether a model is installed and its download's progress, fields in
/// sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(rename = "VisionModelStatus")]
pub struct ModelStatus {
    pub download: DownloadStatus,
    pub installed: bool,
}

/// `GET /api/vision/models/{model_id}/status`.
pub async fn model_status(
    State(s): State<VisionModelsState>,
    Path(model_id): Path<String>,
) -> Json<ModelStatus> {
    let env = env_of(&s.app);
    Json(ModelStatus {
        download: s.models.progress(&model_id).to_wire(),
        installed: s.models.installed(&env, &model_id),
    })
}

#[cfg(test)]
#[path = "vision_models_tests.rs"]
mod tests;
