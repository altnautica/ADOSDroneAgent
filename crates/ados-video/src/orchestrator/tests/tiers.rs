use super::input_stage::streaming_orch;
use super::*;
use crate::config::{CameraLeg, VisionTapConfig};
use crate::encoder::binary_present;
use crate::mediamtx::MAIN_PATH;
use crate::orchestrator::tiers::vision_tier;
use crate::tier::Hotspot;
use crate::wfb_tee::RadioFeed;
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn orch(cameras: &str, dir: &Path) -> VideoOrchestrator {
    let cameras: Vec<CameraLeg> = serde_norway::from_str(cameras).unwrap();
    let config = AgentVideoConfig {
        cameras,
        ..AgentVideoConfig::default()
    };
    let mut o = VideoOrchestrator::new(config, CameraConfig::default(), dir, EncoderEnv::detect());
    o.video_tier_path = Some(dir.join("video-tier.json"));
    o.membership_path = dir.join("fleet-membership.json");
    o
}

const RIBBON: &str = "\
- { id: main, role: primary, source: csi, capture: true, format: yuv420p }
- { id: belly, source: /dev/video4 }
";

fn idle(label: &str) -> ManagedProcess {
    ManagedProcess::spawn(label, "sleep", &["30".to_string()]).unwrap()
}

/// A streaming dual-encode drone: `main`, the second output, the radio tap and
/// mediamtx are stand-in processes, so whatever is respawned changes its PID.
async fn dual_streaming(dir: &Path) -> VideoOrchestrator {
    let ready = Arc::new(AtomicBool::new(false));
    let donor = streaming_orch(dir, "rtsp://127.0.0.1:9/unused", ready).await;
    let mut o = orch(RIBBON, dir);
    o.mediamtx = donor.mediamtx;
    o.encoder_type = Some(EncoderKind::Ffmpeg);
    o.encoder = Some(idle("encoder"));
    o.secondary_encoders = vec![(GRID_PATH.to_string(), idle("encoder-grid"))];
    o.wfb_tee = Some(idle("wfb_tee"));
    o.wfb_tee_feed = RadioFeed::whole(GRID_PATH);
    o.state = PipelineState::Running;
    o
}

fn second_settings(o: &VideoOrchestrator) -> EncoderSettings {
    o.second_output().expect("a dual-encode drone").settings()
}

fn second_pid(o: &VideoOrchestrator) -> Option<u32> {
    let found = o.secondary_encoders.iter().find(|(id, _)| id == GRID_PATH);
    found.and_then(|(_, p)| p.pid())
}

#[test]
fn a_captured_primary_runs_two_outputs_and_any_other_camera_one() {
    let dir = tempfile::tempdir().unwrap();
    let o = orch(RIBBON, dir.path());
    assert!(o.dual());
    // `main` is the operator's from the first frame; the boot tier is the
    // second output's.
    assert_eq!(o.live_encoder_settings(), VideoTier::Main.settings());
    assert_eq!(second_settings(&o), VideoTier::Low.settings());
    let second = o.second_output().unwrap();
    assert_eq!(second.source, "framebus://main/grid");
    let main = o.legs.iter().find(|l| l.is_primary).unwrap();
    assert_eq!(second.framebus_input, main.framebus_input);
    // Published before any encoder has started.
    assert!(o.encoder_control().applied().state.dual);
    // Both paths are served, and the radio carries the small one.
    let paths: Vec<String> = o.legs_to_streams().into_iter().map(|(p, _)| p).collect();
    assert_eq!(paths, ["main", "belly", "grid"]);
    assert_eq!(o.radio_feed().path, GRID_PATH);

    // A second captured camera does not make the drone dual.
    let single = orch(
        "- { id: front, role: primary, source: /dev/video0 }\n\
         - { id: down, source: /dev/video2, capture: true }\n",
        dir.path(),
    );
    assert!(!single.dual());
    assert_eq!(single.live_encoder_settings(), VideoTier::Low.settings());
    assert_eq!(single.radio_feed().path, MAIN_PATH);
}

#[test]
fn a_camera_cannot_take_the_second_outputs_path() {
    let dir = tempfile::tempdir().unwrap();
    let o = orch(
        "- { id: main, role: primary, source: csi, capture: true }\n\
         - { id: grid, source: /dev/video4 }\n",
        dir.path(),
    );
    let on_grid: Vec<&str> = o
        .legs
        .iter()
        .filter(|l| l.id == GRID_PATH)
        .map(|l| l.source.as_str())
        .collect();
    assert_eq!(on_grid, ["framebus://main/grid"]);
}

#[test]
fn an_attached_engine_gets_no_tap_on_a_captured_primary() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = orch(RIBBON, dir.path());
    o.config.vision.enabled = true;
    assert!(!o.vision_enabled());
    let mut single = orch("- { id: front, source: /dev/video0 }\n", dir.path());
    single.config.vision.enabled = true;
    assert!(single.vision_enabled());
}

#[test]
fn the_vision_lease_asks_for_the_smallest_tier_that_serves_the_detector() {
    let tap = |fps, width| VisionTapConfig {
        fps,
        width,
        ..VisionTapConfig::default()
    };
    assert_eq!(vision_tier(&tap(10, 640), 0), VideoTier::Low);
    assert_eq!(vision_tier(&tap(1, 320), 0), VideoTier::Thumb);
    assert_eq!(vision_tier(&tap(15, 640), 0), VideoTier::Grid);
    assert_eq!(vision_tier(&tap(10, 1280), 0), VideoTier::Main);
    assert_eq!(vision_tier(&tap(60, 640), 0), VideoTier::Main);
    // A quarter turn makes the picture as wide as the tier is high.
    assert_eq!(vision_tier(&tap(10, 640), 90), VideoTier::Main);
    assert_eq!(vision_tier(&tap(10, 360), 270), VideoTier::Low);
}

/// The point of two encodes: no tier change restarts `main`.
#[tokio::test]
async fn a_tier_change_on_a_dual_drone_leaves_the_main_encoder_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = dual_streaming(dir.path()).await;
    let main_pid = o.encoder.as_ref().unwrap().pid();
    let grid_pid = second_pid(&o);

    o.encoder_control().request_tier(VideoTier::Grid);
    o.apply_desired_encoder().await;
    assert_eq!(second_settings(&o), VideoTier::Grid.settings());
    assert_ne!(second_pid(&o), grid_pid, "the second output was replaced");
    assert_eq!(o.encoder.as_ref().unwrap().pid(), main_pid);
    assert_eq!(o.live_encoder_settings(), VideoTier::Main.settings());

    // The state describes the output the tier is on.
    let state = o.encoder_control().applied().state;
    assert_eq!((state.tier, state.dual), (VideoTier::Grid, true));
    assert_eq!(state.settings(), VideoTier::Grid.settings());
    assert_eq!(state.encoder_respawns, 0);
}

#[tokio::test]
async fn a_focus_on_a_dual_drone_restarts_neither_encoder_and_moves_the_radio() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = dual_streaming(dir.path()).await;
    let main_pid = o.encoder.as_ref().unwrap().pid();
    let grid_pid = second_pid(&o);

    let control = o.encoder_control();
    control.set_lease(
        "viewer",
        VideoTier::Main,
        std::time::Duration::from_secs(30),
    );
    o.apply_desired_encoder().await;
    assert_eq!(o.encoder.as_ref().unwrap().pid(), main_pid);
    assert_eq!(second_pid(&o), grid_pid);
    let applied = control.applied();
    assert!(!applied.restarted);
    assert_eq!(applied.state.settings(), VideoTier::Main.settings());
    // The radio now carries `main`: its tap on the other path is gone, and the
    // ladder starts it once `main` is published (this mediamtx says it is not).
    assert_eq!(o.radio_feed().path, MAIN_PATH);
    assert!(o.wfb_tee.is_none());

    control.release_lease("viewer");
    o.apply_desired_encoder().await;
    assert_eq!(second_pid(&o), grid_pid);
    assert_eq!(o.radio_feed().path, GRID_PATH);
}

#[test]
fn a_ceiling_clamps_both_outputs_whatever_the_tier() {
    let dir = tempfile::tempdir().unwrap();
    let o = orch(RIBBON, dir.path());
    let control = o.encoder_control();
    control.request_tier(VideoTier::Grid);
    control.request_ceiling(Some(500));
    let below = o.encoder_target();
    assert_eq!(below.primary.bitrate_kbps, 500);
    assert_eq!(below.second.unwrap().bitrate_kbps, 500);
    // So a focus finds `main` already clamped, and has nothing to restart.
    control.request_tier(VideoTier::Main);
    assert_eq!(o.encoder_target().primary, below.primary);
}

/// A camera one encoder owns: one respawn per change, none for a request that
/// changes nothing.
#[tokio::test]
async fn a_single_encoder_drone_respawns_once_per_change() {
    if !binary_present("ffmpeg") {
        eprintln!("ffmpeg not installed: respawn run skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ready = Arc::new(AtomicBool::new(false));
    let mut o = streaming_orch(dir.path(), "rtsp://127.0.0.1:9/cam", ready).await;
    o.video_tier_path = Some(dir.path().join("video-tier.json"));
    o.refresh_discovery(true).await;
    let control = o.encoder_control();
    let lease = std::time::Duration::from_secs(30);

    control.set_lease("viewer", VideoTier::Main, lease);
    o.apply_desired_encoder().await;
    assert_eq!(o.encoder_respawns, 1);
    // A renewal, and a second viewer at the same tier.
    control.set_lease("viewer", VideoTier::Main, lease);
    o.apply_desired_encoder().await;
    control.set_lease("other", VideoTier::Main, lease);
    o.apply_desired_encoder().await;
    assert_eq!(o.encoder_respawns, 1);
    control.release_lease("viewer");
    control.release_lease("other");
    o.apply_desired_encoder().await;
    assert_eq!(o.encoder_respawns, 2);
    let state = control.applied().state;
    assert_eq!((state.tier, state.dual), (VideoTier::Low, false));
    assert_eq!(state.encoder_respawns, 2);
}

/// The radio's part of a fallback on a dual-encode drone, from the tap alone:
/// no step of it restarts `main`, and only the hotspot's going restarts `grid`.
#[tokio::test]
async fn the_radio_tap_follows_the_hotspot_and_the_focus_with_no_encoder_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = dual_streaming(dir.path()).await;
    o.config.mode = "wfb".into();
    let lease = std::time::Duration::from_secs(60);
    let control = o.encoder_control();
    o.on_hotspot(Hotspot::On);
    control.set_lease("fleet-gs", VideoTier::Grid, lease);
    o.apply_desired_encoder().await;
    let (main_pid, grid_pid) = (o.encoder.as_ref().unwrap().pid(), second_pid(&o));

    // The station pulls the whole of `grid` over the hotspot; the radio gets a keyframe of it now
    // and then.
    assert_eq!(second_settings(&o), VideoTier::Grid.settings());
    assert_eq!(o.radio_feed(), RadioFeed::keyframes(GRID_PATH, 15));
    let radio = |o: &VideoOrchestrator| o.encoder_control().applied().state.radio_tier;
    assert_eq!(radio(&o), Some(VideoTier::Thumb));
    // A node that cannot thin says what it sends instead.
    o.tap_can_thin = Some(false);
    assert_eq!(o.radio_feed(), RadioFeed::whole(GRID_PATH));
    assert_eq!(o.radio_tier(), Some(VideoTier::Grid));
    o.tap_can_thin = None;

    // The radio is to carry full video, and then not.
    for (tier, path) in [(VideoTier::Main, MAIN_PATH), (VideoTier::Low, GRID_PATH)] {
        o.wfb_tee = Some(idle("wfb_tee"));
        o.wfb_tee_feed = o.radio_feed();
        control.set_radio_lease("station", tier, lease);
        o.apply_desired_encoder().await;
        assert_eq!(o.radio_feed(), RadioFeed::whole(path));
        assert!(o.wfb_tee.is_none(), "the tap left what it was reading");
    }
    assert_eq!(o.encoder.as_ref().unwrap().pid(), main_pid);
    assert_eq!(second_pid(&o), grid_pid);
    let state = control.applied().state;
    assert_eq!(state.encoder_respawns, 0);
    // The whole of `grid` goes out: nobody claims this output is `low`.
    assert_eq!(state.radio_tier, Some(VideoTier::Grid));

    // Out of range: `grid` drops to what the radio can carry.
    o.on_hotspot(Hotspot::Away);
    o.apply_desired_encoder().await;
    assert_eq!(second_settings(&o), VideoTier::Low.settings());
    assert_eq!(o.radio_feed(), RadioFeed::whole(GRID_PATH));
    assert_eq!(radio(&o), Some(VideoTier::Low));
    assert_eq!(o.encoder.as_ref().unwrap().pid(), main_pid);
}

#[test]
fn a_drone_that_joined_a_station_out_of_reach_runs_what_its_radio_can_carry() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = orch(RIBBON, dir.path());
    o.config.mode = "wfb".into();
    let joined = serde_json::json!({
        // Documentation addresses: no node is on their network.
        "gs_device_id": "ground-0001", "gs_key": "0c".repeat(32), "gs_addr": "192.0.2.1",
        "ssid": "ADOS-GS", "slot": 3, "token_digest": "x",
    });
    std::fs::write(&o.membership_path, joined.to_string()).unwrap();
    assert_eq!(Hotspot::read(&o.membership_path), Hotspot::Away);
    let control = o.encoder_control();
    o.on_hotspot(Hotspot::On);
    assert_eq!(control.desired().tier, VideoTier::Grid);
    o.follow_hotspot();
    assert_eq!(control.desired().tier, VideoTier::Low);
}
