use super::*;
use crate::tier::lease::test_support::control_at;
use ados_link_model::encoder::read_state_from;

fn main_default() -> EncoderSettings {
    main_settings(&CameraConfig::default())
}

fn at(tier: VideoTier, ceiling: Option<u32>) -> EncoderSettings {
    resolve(tier, ceiling, main_default())
}

#[test]
fn main_is_the_operators_settings_and_the_default_ones_are_the_ladders() {
    assert_eq!(at(VideoTier::Main, None), VideoTier::Main.settings());
    let own = EncoderSettings {
        width: 1920,
        height: 1080,
        fps: 25,
        bitrate_kbps: 8000,
    };
    assert_eq!(resolve(VideoTier::Main, None, own), own);
    // The lower tiers are fixed, whatever the operator set for `main`.
    for tier in [VideoTier::Thumb, VideoTier::Low, VideoTier::Grid] {
        assert_eq!(resolve(tier, None, own), tier.settings());
    }
}

#[test]
fn the_boot_tier_follows_the_join_then_the_shared_channel() {
    // On the hotspot: the wall's tier, whatever the mode.
    for mode in ["wfb", "lan", "cloud"] {
        assert_eq!(boot_tier(mode, Hotspot::On), VideoTier::Grid, "{mode}");
    }
    // Off it the radio carries the picture, on a channel the fleet shares.
    assert_eq!(boot_tier("wfb", Hotspot::Away), VideoTier::Low);
    assert_eq!(boot_tier("wfb", Hotspot::Never), VideoTier::Low);
    // With no radio there is nothing to fall back to.
    assert_eq!(boot_tier("lan", Hotspot::Away), VideoTier::Grid);
    // Neither: no channel to protect.
    assert_eq!(boot_tier("lan", Hotspot::Never), VideoTier::Main);
}

#[test]
fn the_ceiling_only_ever_reduces_the_bitrate() {
    // `main` on a bad link is clamped down to the rescue rung.
    assert_eq!(at(VideoTier::Main, Some(1200)).bitrate_kbps, 1200);
    // `thumb` is NOT raised to it.
    assert_eq!(at(VideoTier::Thumb, Some(1200)).bitrate_kbps, 50);
    // A ceiling above the tier's nominal value is a no-op.
    assert_eq!(at(VideoTier::Main, Some(9000)).bitrate_kbps, 4000);
}

#[test]
fn the_ceiling_never_touches_geometry_or_frame_rate() {
    let clamped = at(VideoTier::Main, Some(200));
    assert_eq!(
        (clamped.width, clamped.height, clamped.fps),
        (1280, 720, 30)
    );
}

#[test]
fn the_two_setters_compose_without_clobbering_each_other() {
    let ctl = control_at(VideoTier::Thumb);
    let g1 = ctl.request_ceiling(Some(1200));
    let g2 = ctl.request_tier(VideoTier::Main);
    assert!(g2 > g1);
    let d = ctl.desired();
    // The tier request did not wipe the ceiling, nor vice versa.
    assert_eq!(d.tier, VideoTier::Main);
    assert_eq!(d.ceiling_kbps, Some(1200));
    assert_eq!(at(d.tier, d.ceiling_kbps).bitrate_kbps, 1200);
}

#[tokio::test]
async fn a_waiter_unblocks_only_once_its_own_generation_is_applied() {
    let ctl = control_at(VideoTier::Thumb);
    let g = ctl.request_tier(VideoTier::Main);
    // Nothing applied yet: the wait must not resolve.
    assert!(ctl
        .wait_applied(g, Duration::from_millis(20))
        .await
        .is_none());
    let state = EncoderState::new(VideoTier::Main, None, main_default());
    ctl.note_applied(state, g, true);
    let applied = ctl
        .wait_applied(g, Duration::from_millis(20))
        .await
        .unwrap();
    assert_eq!(applied.state.tier, VideoTier::Main);
    assert_eq!(applied.state.bitrate_kbps, 4000);
    assert!(applied.restarted);
}

#[test]
fn the_sidecar_round_trips_and_always_carries_the_ceiling_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video-tier.json");
    let st = EncoderState::new(VideoTier::Main, None, main_default());
    write_sidecar(&path, &st).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw["tier"], "main");
    // `ados-radio` self-heals off this key; it must exist even when clear.
    assert!(raw
        .get("ceiling_kbps")
        .is_some_and(serde_json::Value::is_null));
    assert_eq!(read_state_from(&path).unwrap(), st);
    // No temp file left behind.
    assert!(!path.with_extension("json.tmp").exists());
}
