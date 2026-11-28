//! The video pipeline, WebRTC playback, the camera roster, the attention
//! profile, node-local recording and the native vision routes.

use axum::extract::DefaultBodyLimit;
use axum::routing::post;
use http::Method;

use crate::front::FrontState;
use crate::routes::{
    camera_config, video, video_config_write, video_profile, video_snapshot, video_status, vision,
    vision_detections, vision_detector, vision_upload, whep,
};
use ados_control_core::routes::table::Routes;
use ados_control_gs::routes::gs_recording;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // The composite status (cameras, mediamtx `main` readiness, tool
    // dependencies, WHEP/HLS URLs), the discovered-camera enumeration, a
    // one-shot still, glass-to-glass latency, and the encoder/radio config read
    // plus the link-tuning write.
    r.get_typed("/api/video", video_status::get_video_status)
        .get_typed("/api/video/cameras", video_status::get_video_camera_list)
        .get_typed("/api/video/snapshot", video_snapshot::get_video_snapshot)
        .get_typed("/api/video/latency", video::get_video_latency)
        .get_typed("/api/video/config", video::get_video_config)
        .post_typed("/api/video/config", video_config_write::post_video_config)
        // The reconciled per-node camera roster and the operator write that
        // persists the leg list (the supervisor's merge-by-owner persist).
        .get_typed("/api/video/roster", camera_config::get_video_cameras)
        .put_typed("/api/video/roster", camera_config::put_video_cameras)
        // Attention profile: hero (full video) or thumbnail. GET reads the
        // state, POST sets the base or a hero lease, DELETE releases a lease.
        .get_typed("/api/video/profile", video_profile::get_video_profile)
        .post_typed("/api/video/profile", video_profile::post_video_profile)
        .delete_typed("/api/video/profile", video_profile::delete_video_profile)
        // Node-local recording on any profile, over the recorder the
        // ground-station routes drive.
        .post_typed(
            "/api/video/record/start",
            gs_recording::post_video_record_start,
        )
        .post_typed(
            "/api/video/record/stop",
            gs_recording::post_video_record_stop,
        )
        // WebRTC playback: the WHEP offer and the session-resource teardown and
        // ICE restart, relayed to mediamtx on loopback.
        .post_typed("/whep", whep::post_whep)
        .delete_typed("/whep/{session_id}", whep::delete_whep)
        .patch_typed("/whep/{session_id}", whep::patch_whep)
        // Vision: operator click-to-follow, detection leases, the
        // registered-model read-back, the capability read, the live detection
        // stream and its one-shot poll, and the detector selection. The model
        // cache routes register with the flight domain.
        .post_typed("/api/vision/designate", vision::designate)
        .post_typed("/api/vision/demand", vision::demand)
        .get_typed("/api/vision/status", vision::engine_status)
        .get_typed("/api/vision/capabilities", vision::engine_capabilities)
        .get_typed("/api/vision/detections/ws", vision_detections::stream)
        .get_typed("/api/vision/detections/latest", vision_detections::latest)
        .put_typed("/api/vision/detector", vision_detector::put_detector)
        .delete_typed("/api/vision/detector", vision_detector::delete_detector)
        // Custom-model upload. The default 2 MB body cap is lifted for this one
        // route: a real detector file exceeds it. The handler streams the field
        // to disk chunk by chunk, so the model is never buffered in RAM.
        .method(
            "/api/vision/models/upload",
            Method::POST,
            post(vision_upload::upload_model).layer(DefaultBodyLimit::disable()),
        )
}
