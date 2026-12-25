//! What an outage leaves standing: the status it publishes, and the stages a
//! media server restart must not touch.
#![cfg(unix)]

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ados_protocol::mediamtx_api::ApiKey;
use tokio::net::TcpListener;

use super::input_stage::{closed_port, fake_mediamtx_api, streaming_orch};
use super::*;
use crate::mediamtx::MediamtxManager;
use crate::process::ManagedProcess;

fn camera_state(dir: &std::path::Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(dir.join("camera-state.json")).unwrap()).unwrap()
}

/// While the network camera does not answer, the encoder is held and nothing is
/// published: every tick says `error` and names the source. Once it answers,
/// the source is no longer blamed.
#[tokio::test]
async fn a_held_source_is_published_as_an_error_that_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let source_port = closed_port();
    let source = format!("rtsp://127.0.0.1:{source_port}/cam");
    let ready = Arc::new(AtomicBool::new(false));
    let mut o = streaming_orch(dir.path(), &source, ready).await;
    o.refresh_camera_state().await;
    assert_eq!(camera_state(dir.path())["pipeline_state"], "streaming");

    // The tick that finds the publisher gone holds the encoder; the next one
    // changes nothing. Both publish.
    for _ in 0..2 {
        std::fs::remove_file(dir.path().join("camera-state.json")).unwrap();
        o.tick_running().await;
        assert!(o.source_wait.is_some());
        let state = camera_state(dir.path());
        assert_eq!(state["pipeline_state"], "error");
        let reason = state["pipeline_reason"].as_str().unwrap();
        assert!(reason.contains("camera_source_unreachable"), "{reason}");
    }

    let _camera = TcpListener::bind(("127.0.0.1", source_port)).await.unwrap();
    o.on_source_answered().await;
    o.refresh_camera_state().await;
    let state = camera_state(dir.path());
    assert_ne!(state["pipeline_state"], "streaming", "no packet yet");
    let reason = state["pipeline_reason"].as_str().unwrap_or_default();
    assert!(!reason.contains("camera_source_unreachable"), "{reason}");

    o.stop_stream().await;
}

/// mediamtx dies under an encoder that sends the radio its RTP itself: mediamtx
/// alone is restarted. If nothing reaches the fresh one, the next failure is
/// left to the full restart.
#[tokio::test]
async fn a_dead_media_server_is_restarted_under_the_running_encoder() {
    let dir = tempfile::tempdir().unwrap();
    let camera = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = format!("rtsp://{}/cam", camera.local_addr().unwrap());
    let ready = Arc::new(AtomicBool::new(false));
    let mut o = streaming_orch(dir.path(), &source, Arc::clone(&ready)).await;

    let api = fake_mediamtx_api(ready).await;
    let rtsp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut mediamtx = MediamtxManager::new(dir.path())
        .with_ports(api, rtsp.local_addr().unwrap().port(), 0, 0)
        .with_api_key(ApiKey::new("test-key"))
        .with_command(&["sh", "-c", "exec sleep 30"]);
    let args = vec!["30".to_string()];
    mediamtx.adopt_process(ManagedProcess::spawn("mediamtx", "sleep", &args).unwrap());
    let old_mediamtx = mediamtx.pid();
    let encoder = o.encoder.as_ref().and_then(ManagedProcess::pid);
    std::mem::replace(&mut o.mediamtx, mediamtx).stop().await;

    o.recover_primary(HealthFailure::MediamtxDied).await;
    assert!(o.mediamtx.is_running());
    assert_ne!(o.mediamtx.pid(), old_mediamtx);
    assert_eq!(o.encoder.as_ref().and_then(ManagedProcess::pid), encoder);
    assert_eq!(o.state, PipelineState::Running);
    assert!(!o.first_packet_seen, "the reconnect gets the startup grace");

    let restarted = o.mediamtx.pid();
    assert!(!o.restart_media_server().await);
    assert_eq!(o.mediamtx.pid(), restarted);

    o.stop_stream().await;
}

/// An encoder that does not feed the radio gives nothing to protect.
#[tokio::test]
async fn a_media_server_restart_needs_an_encoder_that_feeds_the_radio() {
    let dir = tempfile::tempdir().unwrap();
    let ready = Arc::new(AtomicBool::new(false));
    let mut o = streaming_orch(dir.path(), "rtsp://127.0.0.1:1/cam", ready).await;
    let mediamtx = o.mediamtx.pid();
    o.encoder_emits_wfb_rtp = false;
    assert!(!o.restart_media_server().await);
    o.encoder_emits_wfb_rtp = true;
    let encoder = o.encoder.take();
    assert!(!o.restart_media_server().await);
    assert_eq!(o.mediamtx.pid(), mediamtx);
    o.encoder = encoder;
    o.stop_stream().await;
}
