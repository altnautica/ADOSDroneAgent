//! The video block.
//!
//! The media server answers with nobody publishing, so its being up is no
//! evidence of video: the pipeline's own verdict outranks it, and only
//! `running` carries addresses. `/api/status/full` follows the same rule.

use ados_control_core::state::AppState;
use ados_protocol::video_status::{
    main_path, path_ready, read_paths_list, read_pipeline_outcome_in, PipelineSidecar,
};
use ados_protocol::ws_ticket::now_unix;

use crate::routes::setup::model::{VideoAccess, VideoStreamAccess};
use crate::routes::setup::Config;

/// The front's own paths of the primary leg.
const PRIMARY_WHEP: &str = "/whep";
const PRIMARY_HLS: &str = "/hls/main/index.m3u8";

/// Read the block. `ground` is whether this node receives its video.
pub async fn access(state: &AppState, config: &Config, ground: bool) -> VideoAccess {
    let pipeline = read_pipeline_outcome_in(&state.paths.run_dir, now_unix() as f64);
    // A failed pipeline is an error whatever the media server says.
    let ready = pipeline.state.as_deref() != Some("error")
        && read_paths_list()
            .await
            .as_ref()
            .and_then(main_path)
            .is_some_and(path_ready);
    judge(pipeline, ready, config, ground)
}

fn judge(pipeline: PipelineSidecar, ready: bool, config: &Config, ground: bool) -> VideoAccess {
    let verdict = pipeline.state.as_deref();
    let state = match verdict {
        Some("error") => "error",
        Some("streaming") if ready => "running",
        Some("streaming" | "starting") => "connecting",
        Some("stopped") => "stopped",
        // A live pipeline that gives no verdict, and a ground station (whose
        // publisher is the drone across the link), have only readiness to go
        // by.
        None if ready && (pipeline.fresh || ground) => "running",
        _ => "not_initialized",
    };
    let running = state == "running";
    let reason = (state == "error").then(|| {
        pipeline
            .reason
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "the video pipeline is in an error state".to_string())
    });
    VideoAccess {
        state: state.to_string(),
        whep_url: running.then(|| PRIMARY_WHEP.to_string()),
        public_whep_url: None,
        hls_url: running.then(|| PRIMARY_HLS.to_string()),
        public_hls_url: None,
        recording: false,
        streams: if running { legs(config) } else { Vec::new() },
        pipeline_state: pipeline.state,
        reason,
        encoder: pipeline.encoder,
        encoder_hw: pipeline.encoder_hw,
    }
}

/// The declared camera legs. The primary one, declared or the first, is always
/// served as `main`; with none declared `main` is the only one.
fn legs(config: &Config) -> Vec<VideoStreamAccess> {
    let leg = |id: &str, role: &str, codec: &str| VideoStreamAccess {
        id: id.to_string(),
        role: role.to_string(),
        codec: codec.to_string(),
        whep_url: Some(format!("/whep?camera={id}")),
        hls_url: Some(format!("/hls/{id}/index.m3u8")),
    };
    let cameras = config.list("/cameras");
    if cameras.is_empty() {
        return vec![leg("main", "", "")];
    }
    let primary = cameras
        .iter()
        .position(|c| c["role"] == "primary")
        .unwrap_or(0);
    let text = |c: &serde_json::Value, key: &str| c[key].as_str().unwrap_or("").to_string();
    cameras
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let id = text(c, "id");
            let id = if i == primary || id.is_empty() {
                "main"
            } else {
                &id
            };
            leg(id, &text(c, "role"), &text(c, "codec"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipeline(state: Option<&str>) -> PipelineSidecar {
        PipelineSidecar {
            fresh: true,
            state: state.map(str::to_string),
            encoder: Some("ffmpeg-h264_v4l2m2m".into()),
            encoder_hw: Some(true),
            ..PipelineSidecar::default()
        }
    }

    #[test]
    fn only_a_streaming_pipeline_with_a_publisher_is_running() {
        let config = Config::of("");
        let state = |p: PipelineSidecar, ready, ground| judge(p, ready, &config, ground).state;
        assert_eq!(state(pipeline(Some("streaming")), true, false), "running");
        assert_eq!(
            state(pipeline(Some("streaming")), false, false),
            "connecting"
        );
        assert_eq!(state(pipeline(Some("starting")), true, false), "connecting");
        // A bound media server is not video.
        assert_eq!(state(pipeline(Some("stopped")), true, false), "stopped");
        let silent = PipelineSidecar::default;
        assert_eq!(state(silent(), true, false), "not_initialized");
        assert_eq!(state(silent(), true, true), "running");
        assert_eq!(state(silent(), false, true), "not_initialized");
        assert_eq!(state(pipeline(None), true, false), "running");
    }

    #[test]
    fn a_failed_pipeline_says_why_and_offers_no_address() {
        let config = Config::of("");
        let failed = PipelineSidecar {
            reason: Some("no usable encoder".into()),
            ..pipeline(Some("error"))
        };
        let v = judge(failed, true, &config, false);
        assert_eq!(v.reason.as_deref(), Some("no usable encoder"));
        assert!(v.whep_url.is_none() && v.streams.is_empty());
        assert_eq!(v.encoder_hw, Some(true));
        assert!(judge(pipeline(Some("error")), false, &config, false)
            .reason
            .is_some());
    }

    #[test]
    fn the_primary_leg_is_served_as_main() {
        let config = Config::of(
            "cameras:\n\
             - {id: belly, role: secondary, source: /dev/video2, codec: h264}\n\
             - {id: front, role: primary, source: /dev/video0, codec: h265}\n",
        );
        let v = judge(pipeline(Some("streaming")), true, &config, false);
        assert_eq!(v.whep_url.as_deref(), Some("/whep"));
        let legs: Vec<_> = v
            .streams
            .iter()
            .map(|s| (s.id.as_str(), s.codec.as_str()))
            .collect();
        assert_eq!(legs, [("belly", "h264"), ("main", "h265")]);
        assert_eq!(v.streams[0].whep_url.as_deref(), Some("/whep?camera=belly"));
        assert_eq!(
            v.streams[0].hls_url.as_deref(),
            Some("/hls/belly/index.m3u8")
        );
        let single = legs_of("");
        assert_eq!(single, ["main"]);
    }

    fn legs_of(yaml: &str) -> Vec<String> {
        super::legs(&Config::of(yaml))
            .into_iter()
            .map(|l| l.id)
            .collect()
    }
}
