//! The flight surface: the text-command executor and its catalog, the FC
//! parameter reads and write, the navigation reads and stream, the
//! command-authority stream, the gimbal rate pad, the vehicle's MAVLink camera,
//! the flight-controller setup wizards and the vision model cache.

use axum::extract::FromRef;

use ados_control_core::routes::table::Routes;
use ados_control_core::state::AppState;

use crate::routes::camera_mavlink::CameraState;
use crate::routes::vision_models::VisionModelsState;
use crate::routes::{
    camera_mavlink, command, fc_setup, gimbal_rate, nav, params, params_single, params_write,
    pilot, vision_models,
};

pub fn register<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
    CameraState: FromRef<S>,
    VisionModelsState: FromRef<S>,
{
    let r = commands_and_params(r);
    let r = navigation(r);
    let r = pilot_and_camera(r);
    let r = models(r);
    setup(r)
}

/// The vision model cache: the registry and installed list, a board-matched
/// background download and its progress.
fn models<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    VisionModelsState: FromRef<S>,
{
    r.get_typed("/api/vision/models", vision_models::list_models)
        .post_typed(
            "/api/vision/models/{model_id}/download",
            vision_models::download_model,
        )
        .get_typed(
            "/api/vision/models/{model_id}/status",
            vision_models::model_status,
        )
}

/// The fire-and-forget text-command executor (auth-gated when paired), the
/// static command catalog, the cached FC parameter list, and the single-param
/// read and write sharing one path (the write sends a PARAM_SET to the FC).
fn commands_and_params<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
{
    r.post_typed("/api/command", command::execute_command)
        .get_typed("/api/commands", command::list_commands)
        .get_typed("/api/params", params::get_all_params)
        .get_typed("/api/params/{name}", params_single::get_param)
        .post_typed("/api/params/{name}", params_write::set_param)
}

/// The nav status read, the live occupancy map, the mission mirror, and the
/// nav stream.
fn navigation<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
{
    r.get_typed("/api/v1/nav/status", nav::get_nav_status)
        .get_typed("/api/v1/map/live", nav::get_map_live)
        .get_typed("/api/v1/mission", nav::get_mission)
        .ws("/api/v1/nav/stream", nav::ws_nav_stream)
}

/// The command-authority stream, the operator's gimbal rate pad and the
/// vehicle's MAVLink camera (photo and zoom).
fn pilot_and_camera<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
    CameraState: FromRef<S>,
{
    r.ws("/api/v1/pilot/stream", pilot::ws_pilot_stream)
        .get_typed("/api/v1/pilot/target", pilot::target::get_pilot_target)
        .get_typed("/api/v1/gimbal/rate", gimbal_rate::get_gimbal_rate)
        .post_typed("/api/v1/gimbal/rate", gimbal_rate::post_gimbal_rate)
        .get_typed("/api/v1/camera/mavlink", camera_mavlink::list_cameras)
        .post_typed(
            "/api/v1/camera/mavlink/capture",
            camera_mavlink::post_capture,
        )
        .post_typed("/api/v1/camera/mavlink/zoom", camera_mavlink::post_zoom)
}

/// Aircraft setup: the flight-controller setup and tuning wizards.
fn setup<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
{
    r.get_typed("/api/v1/fc-setup", fc_setup::get_fc_setup)
        .post_typed("/api/v1/fc-setup/revert", fc_setup::post_revert)
        .post_typed("/api/v1/fc-setup/{wizard}/start", fc_setup::post_start)
        .post_typed("/api/v1/fc-setup/{wizard}/resume", fc_setup::post_resume)
        .post_typed("/api/v1/fc-setup/{wizard}/abort", fc_setup::post_abort)
        .post_typed(
            "/api/v1/fc-setup/{wizard}/steps/{step}/run",
            fc_setup::post_run_step,
        )
        .post_typed(
            "/api/v1/fc-setup/{wizard}/steps/{step}/actions/{action}",
            fc_setup::post_action,
        )
        .ws("/api/v1/fc-setup/stream", fc_setup::ws_fc_setup_stream)
}

/// The navigation routes alone over `state`, for the route tests: no front
/// layers (the armed and visor interlocks, the fallback) wrap them.
#[cfg(test)]
pub(crate) fn nav_test_router(state: AppState) -> axum::Router {
    navigation(Routes::new()).into_parts().0.with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct TestFront {
        app: AppState,
        camera: CameraState,
        models: VisionModelsState,
    }

    impl FromRef<TestFront> for AppState {
        fn from_ref(s: &TestFront) -> Self {
            s.app.clone()
        }
    }

    impl FromRef<TestFront> for CameraState {
        fn from_ref(s: &TestFront) -> Self {
            s.camera.clone()
        }
    }

    impl FromRef<TestFront> for VisionModelsState {
        fn from_ref(s: &TestFront) -> Self {
            s.models.clone()
        }
    }

    #[test]
    fn the_camera_and_model_routes_are_served_natively() {
        let table = register::<TestFront>(Routes::new()).into_parts().1;
        for (method, path) in [
            ("GET", "/api/v1/camera/mavlink"),
            ("POST", "/api/v1/camera/mavlink/capture"),
            ("POST", "/api/v1/camera/mavlink/zoom"),
            ("GET", "/api/vision/models"),
            ("POST", "/api/vision/models/{model_id}/download"),
            ("GET", "/api/vision/models/{model_id}/status"),
        ] {
            assert!(
                table.iter().any(|r| r.path == path && r.label() == method),
                "{method} {path} is not registered"
            );
        }
    }

    /// The routes whose answer is not a body this front shapes: the nav hub's
    /// per-kind latest payloads and live map tiles (the plugin topics'
    /// payloads, verbatim), the router's mission mirror, and the pilot setup
    /// engine's replies.
    const OPEN: &[&str] = &[
        "/api/v1/nav/status",
        "/api/v1/map/live",
        "/api/v1/mission",
        "/api/v1/fc-setup",
        "/api/v1/fc-setup/revert",
        "/api/v1/fc-setup/{wizard}/start",
        "/api/v1/fc-setup/{wizard}/resume",
        "/api/v1/fc-setup/{wizard}/abort",
        "/api/v1/fc-setup/{wizard}/steps/{step}/run",
        "/api/v1/fc-setup/{wizard}/steps/{step}/actions/{action}",
    ];

    /// Every flight route declares the type it answers with, except the
    /// passthroughs, and no two answer types share a schema name.
    #[test]
    fn every_route_declares_its_answer_but_the_passthroughs() {
        let table = register::<TestFront>(Routes::new()).into_parts().1;
        let mut schemas = std::collections::BTreeMap::new();
        for route in table.iter().filter(|r| !r.websocket) {
            let open = OPEN.contains(&route.path);
            match &route.response {
                Some(wire) if !wire.is_open() => {
                    assert!(!open, "{} {} is typed now", route.label(), route.path);
                    let schema = serde_json::to_value(wire.root_schema()).unwrap();
                    if let Some(prev) = schemas.insert(wire.name().into_owned(), schema.clone()) {
                        assert_eq!(prev, schema, "two schemas named {}", wire.name());
                    }
                }
                _ => assert!(open, "{} {} declares no answer", route.label(), route.path),
            }
        }
    }
}
