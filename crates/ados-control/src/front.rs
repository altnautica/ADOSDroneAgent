//! The served router's state: the shared app state plus each route domain's own
//! sub-state, handed to its handlers through axum's `FromRef`. A domain's
//! handlers name only the state they read, so only the plugin surface links the
//! plugin host, only the camera routes hold the camera registry and only the
//! vision model routes hold the model cache.

use std::sync::Arc;

use axum::extract::FromRef;

use ados_control_core::state::AppState;

use ados_protocol::armed::judgement::VehicleArmed;

use ados_control_flight::routes::camera_mavlink::{CameraState, MavlinkCameras};
use ados_control_flight::routes::vision_models::VisionModelsState;
use ados_control_flight::vision_models::{deliver_manifest_models, ModelEnv, ModelManager};
use ados_control_plugins::routes::plugins_lifecycle::{
    ModelDelivery, PluginLifecycle, PluginsState,
};

/// The state the served router carries. Cheap to clone: every field is an
/// `Arc` or a small owned value.
#[derive(Clone)]
pub struct FrontState {
    pub app: AppState,
    /// The plugin lifecycle the `/api/plugins/*` routes drive.
    pub plugins: PluginLifecycle,
    /// The MAVLink cameras that answered `CAMERA_INFORMATION`, which the
    /// `/api/v1/camera/mavlink*` routes list and address.
    pub mavlink_cameras: MavlinkCameras,
    /// The vision model cache the `/api/vision/models*` routes share.
    pub vision_models: ModelManager,
    /// The armed judgement the interlock asks.
    pub vehicle_armed: VehicleArmed,
}

impl FrontState {
    /// The production front over `app`: the live plugin lifecycle delivering
    /// plugin models into the vision model cache, an empty camera registry and
    /// an empty model cache.
    pub fn new(app: AppState) -> Self {
        Self {
            plugins: PluginLifecycle::production(app.board_path.clone())
                .with_model_delivery(model_delivery(&app)),
            mavlink_cameras: MavlinkCameras::default(),
            vision_models: ModelManager::new(),
            vehicle_armed: VehicleArmed::default(),
            app,
        }
    }

    /// Share the armed judgement another task already feeds (the daemon hands
    /// the radio applier's here).
    pub fn with_vehicle_armed(mut self, vehicle_armed: VehicleArmed) -> Self {
        self.vehicle_armed = vehicle_armed;
        self
    }

    /// Replace the plugin lifecycle (a test points it at a tempdir layout).
    pub fn with_plugins(mut self, plugins: PluginLifecycle) -> Self {
        self.plugins = plugins;
        self
    }
}

/// Plugin model delivery into the models dir, resolving the vision config and
/// the board identity at each delivery.
fn model_delivery(app: &AppState) -> ModelDelivery {
    let paths = Arc::clone(&app.paths);
    let board = app.board_path.clone();
    Arc::new(move |entries| {
        let env = ModelEnv::load(&paths.config, &board, &paths.etc_dir);
        Box::pin(async move { deliver_manifest_models(&env, &entries).await })
    })
}

impl FromRef<FrontState> for AppState {
    fn from_ref(front: &FrontState) -> Self {
        front.app.clone()
    }
}

impl FromRef<FrontState> for PluginsState {
    fn from_ref(front: &FrontState) -> Self {
        PluginsState {
            app: front.app.clone(),
            plugins: front.plugins.clone(),
        }
    }
}

impl FromRef<FrontState> for CameraState {
    fn from_ref(front: &FrontState) -> Self {
        CameraState {
            app: front.app.clone(),
            mavlink_cameras: front.mavlink_cameras.clone(),
        }
    }
}

impl FromRef<FrontState> for VisionModelsState {
    fn from_ref(front: &FrontState) -> Self {
        VisionModelsState {
            app: front.app.clone(),
            models: front.vision_models.clone(),
        }
    }
}
