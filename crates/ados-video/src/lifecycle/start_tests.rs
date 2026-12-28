//! Starting without a primary camera, and what a copied network stream does
//! under a tier change and a bitrate ceiling.

use super::*;
use crate::config::{AgentVideoConfig, CameraConfig, CameraLeg};
use crate::encoder::{EncoderEnv, EncoderKind};
use ados_link_model::encoder::VideoTier;
use ados_protocol::hwcaps::{AbsenceReason, Probed};

fn env() -> EncoderEnv {
    EncoderEnv {
        hw_h264: Probed::absent(AbsenceReason::NodeMissing),
        has_mpph264enc: false,
        has_omxh264videoenc: false,
        has_rtspclientsink: false,
        encoder_api: "unknown".into(),
        pi5_class: false,
        cpu_threads: 4,
    }
}

/// A node whose front camera is unplugged, with a second local camera and a
/// network one. mediamtx is a stand-in process; `rtsp_port` must have a listener
/// for its start to be seen as ready.
#[cfg(unix)]
fn node_without_its_primary(dir: &std::path::Path, rtsp_port: u16) -> VideoOrchestrator {
    let cameras: Vec<CameraLeg> = serde_norway::from_str(
        "- {id: front, role: primary, source: /dev/video-ados-absent}\n\
         - {id: belly, role: down, source: /dev/video-ados-belly}\n\
         - {id: mast, role: rear, source: 'rtsp://127.0.0.1:1/cam'}\n",
    )
    .unwrap();
    let config = AgentVideoConfig {
        cameras,
        ..AgentVideoConfig::default()
    };
    let mut o = VideoOrchestrator::new(config, CameraConfig::default(), dir, env());
    o.mediamtx = crate::mediamtx::MediamtxManager::new(dir)
        .with_ports(1, rtsp_port, 0, 0)
        .with_command(&["sh", "-c", "exec sleep 30"]);
    o.camera_probe = Vec::new;
    o.camera_state_path = Some(dir.join("camera-state.json"));
    o.video_streams_path = Some(dir.join("video-streams.json"));
    o.video_tier_path = Some(dir.join("video-tier.json"));
    o
}

/// A missing primary costs the primary only: the media server and the other
/// legs come up, the status names the missing device, and a retry leaves what
/// is already serving alone.
#[cfg(unix)]
#[tokio::test]
async fn the_other_cameras_are_served_without_the_primary() {
    let dir = tempfile::tempdir().unwrap();
    let rtsp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut o = node_without_its_primary(dir.path(), rtsp.local_addr().unwrap().port());

    assert!(!o.start_stream().await);
    assert_eq!(o.state, PipelineState::Error);
    assert_eq!(o.last_start_error, StartError::PrimaryCameraMissing);
    assert!(o.encoder.is_none(), "no other camera stands in for it");
    assert!(o.mediamtx.is_running());
    let config = std::fs::read_to_string(o.mediamtx.config_path()).unwrap();
    assert!(config.contains("mast"), "{config}");
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("camera-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["pipeline_state"], "error");

    // The belly camera's own encoder was started, where this host has one.
    let can_encode = detect_encoder_for_camera(
        CameraType::Usb,
        binary_present("rpicam-vid"),
        binary_present("ffmpeg"),
        binary_present("gst-launch-1.0"),
    )
    .is_some();
    let started: Vec<&str> = o
        .secondary_encoders
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    let expected: &[&str] = if can_encode { &["belly"] } else { &[] };
    assert_eq!(started, expected);

    // The health tick's retry keeps the media server and a running leg.
    let args = vec!["30".to_string()];
    let belly = ManagedProcess::spawn("encoder-belly", "sleep", &args).unwrap();
    let belly_pid = belly.pid();
    o.note_secondary_spawned("belly", belly);
    let mediamtx_pid = o.mediamtx.pid();
    assert!(!o.start_stream().await);
    assert_eq!(o.mediamtx.pid(), mediamtx_pid);
    assert_eq!(o.secondary_encoders.len(), 1);
    assert_eq!(o.secondary_encoders[0].1.pid(), belly_pid);

    o.stop_stream().await;
}

/// A node with one camera has nothing to serve until it is there.
#[cfg(unix)]
#[tokio::test]
async fn a_lone_missing_camera_starts_no_media_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = node_without_its_primary(dir.path(), 1);
    o.legs.retain(|l| l.is_primary);
    assert!(!o.start_stream().await);
    assert!(!o.mediamtx.is_running());
    assert!(o.secondary_encoders.is_empty());
}

fn passthrough_orch(dir: &std::path::Path) -> VideoOrchestrator {
    let camera = CameraConfig {
        source: "rtsp://10.0.0.9:554/live".into(),
        passthrough: true,
        ..CameraConfig::default()
    };
    let mut o = VideoOrchestrator::new(AgentVideoConfig::default(), camera, dir, env());
    o.video_tier_path = Some(dir.join("video-tier.json"));
    o
}

fn codec_of(o: &VideoOrchestrator) -> String {
    let source = o.camera_cfg.source.clone();
    let camera = CameraInfo {
        camera_type: CameraType::Ip,
        device_path: source.clone(),
        capabilities: vec!["rtsp".into()],
    };
    let argv = o
        .build_primary_encoder_command(&camera, &source, EncoderKind::Ffmpeg)
        .unwrap()
        .tokens();
    let at = argv.iter().position(|t| t == "-c:v").expect("a codec");
    argv[at + 1].clone()
}

/// `main` is the camera's own stream; a lower tier, which exists to send less,
/// is always re-encoded.
#[tokio::test]
async fn only_the_main_tier_copies_the_network_camera() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = passthrough_orch(dir.path());
    o.encoder_control().request_tier(VideoTier::Main);
    o.apply_desired_encoder().await;
    assert_eq!(codec_of(&o), "copy");
    o.encoder_control().request_tier(VideoTier::Thumb);
    o.apply_desired_encoder().await;
    assert_eq!(codec_of(&o), "libx264");
}

/// A copied stream has its camera's bitrate, so a ceiling cannot be applied to
/// it: the encoder is left running and the ceiling is published as held.
#[tokio::test]
async fn a_ceiling_never_respawns_a_copied_stream() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = passthrough_orch(dir.path());
    o.encoder_control().request_tier(VideoTier::Main);
    o.apply_desired_encoder().await;
    let main = o.live_encoder_settings();
    o.state = PipelineState::Running;

    for ceiling in [Some(1000), Some(300), None] {
        o.encoder_control().request_ceiling(ceiling);
        o.apply_desired_encoder().await;
        let applied = o.encoder_control().applied();
        assert!(!applied.restarted);
        assert_eq!(applied.state.ceiling_deferred, ceiling.is_some());
        assert_eq!(o.live_encoder_settings(), main);
    }
    assert_eq!(o.encoder_respawns, 0);
}

/// A dual-encode drone with nothing running.
fn dual_orch(dir: &std::path::Path, sei_latency: bool) -> VideoOrchestrator {
    let cameras: Vec<CameraLeg> = serde_norway::from_str(
        "- { id: main, role: primary, source: csi, capture: true, format: yuv420p }",
    )
    .unwrap();
    let config = AgentVideoConfig {
        cameras,
        wfb: crate::config::WfbVideoConfig { sei_latency },
        ..AgentVideoConfig::default()
    };
    VideoOrchestrator::new(config, CameraConfig::default(), dir, env())
}

/// The argv of `main` and of the second output.
fn dual_commands(o: &VideoOrchestrator) -> Option<[Vec<String>; 2]> {
    if !binary_present("ffmpeg") {
        eprintln!("ffmpeg not installed: dual argv skipped");
        return None;
    }
    let source = o.camera_cfg.source.clone();
    let camera = CameraInfo {
        camera_type: CameraType::Framebus,
        device_path: source.clone(),
        capabilities: vec!["framebus".into()],
    };
    let main = o
        .build_primary_encoder_command(&camera, &source, EncoderKind::Ffmpeg)
        .unwrap();
    let (_, second) = o.secondary_command(o.second_output().unwrap()).unwrap();
    Some([main.tokens(), second.tokens()])
}

fn value_of<'a>(argv: &'a [String], flag: &str) -> &'a str {
    let at = argv.iter().position(|t| t == flag).expect(flag);
    &argv[at + 1]
}

#[test]
fn a_captured_primary_is_encoded_twice_each_from_its_own_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = dual_orch(dir.path(), false);
    let grid = ados_link_model::encoder::VideoTier::Grid.settings();
    let second = o.legs.iter_mut().find(|l| l.id == "grid").unwrap();
    second.set_settings(grid);
    let Some([main, second]) = dual_commands(&o) else {
        return;
    };
    for (argv, path, pipe, rate, bufsize, gop) in [
        (&main, "main", "framebus-main.fifo", "4000k", "533k", "15"),
        (
            &second,
            "grid",
            "framebus-main.grid.fifo",
            "800k",
            "213k",
            "7",
        ),
    ] {
        assert_eq!(value_of(argv, "-video_size"), "1280x720", "{argv:?}");
        assert_eq!(value_of(argv, "-pix_fmt"), "yuv420p", "{argv:?}");
        assert!(value_of(argv, "-i").ends_with(pipe), "{argv:?}");
        assert_eq!(value_of(argv, "-c:v"), "libx264", "{argv:?}");
        assert_eq!(value_of(argv, "-b:v"), rate, "{argv:?}");
        assert_eq!(value_of(argv, "-maxrate"), rate, "{argv:?}");
        assert_eq!(value_of(argv, "-bufsize"), bufsize, "{argv:?}");
        assert_eq!(value_of(argv, "-g"), gop, "{argv:?}");
        assert!(value_of(argv, "-bsf:v").contains("dump_extra=freq=keyframe"));
        assert!(
            argv.last().unwrap().ends_with(&format!("/{path}")),
            "{argv:?}"
        );
        // Neither sends the radio's copy: the tap picks the path by tier.
        assert!(!crate::wfb_tee::cmd_emits_wfb_rtp(argv), "{argv:?}");
    }
    assert!(!main.iter().any(|t| t == "-s"), "{main:?}");
    assert_eq!(value_of(&second, "-s"), "848x480", "{second:?}");
    assert_eq!(value_of(&second, "-framerate"), "15", "{second:?}");
}

/// The latency reading follows the picture on screen, whichever path that is.
#[test]
fn both_outputs_carry_the_latency_marker() {
    let dir = tempfile::tempdir().unwrap();
    let o = dual_orch(dir.path(), true);
    let Some(commands) = dual_commands(&o) else {
        return;
    };
    for argv in commands {
        let stage = argv
            .iter()
            .filter(|t| *t == crate::encoder::SEI_STAGE_TOKEN);
        assert_eq!(stage.count(), 1, "{argv:?}");
    }
}
