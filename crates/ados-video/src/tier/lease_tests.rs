use ados_link_model::encoder::VISION_LEASE_HOLDER;

use super::test_support::{boot_state, spawn_applier, ManualClock};
use super::*;

fn control_at(base: VideoTier, clock: &Arc<ManualClock>) -> Arc<EncoderControl> {
    EncoderControl::with_clock(boot_state(base), clock.clone())
}

/// The tier and the second output's tier.
fn outputs(ctl: &EncoderControl) -> (VideoTier, VideoTier) {
    let d = ctl.desired();
    (d.tier, d.second_output)
}

#[test]
fn an_attached_engine_raises_a_low_base_and_never_lowers_a_high_one() {
    use VideoTier::{Grid, Low, Main, Thumb};
    for (base, needs, tier, second) in [
        (Main, Low, Main, Grid),
        (Grid, Low, Grid, Grid),
        (Low, Low, Low, Low),
        (Thumb, Low, Low, Low),
        // `main` meets this one, so a dual drone's other output stays put.
        (Thumb, Main, Main, Thumb),
    ] {
        let ctl = control_at(base, &ManualClock::new());
        let before = outputs(&ctl);
        let (engine, _) = ctl.hold_lease(VISION_LEASE_HOLDER, needs);
        assert_eq!(outputs(&ctl), (tier, second), "{base} with {needs}");
        drop(engine);
        assert_eq!(outputs(&ctl), before, "{base} after the engine left");
    }
}

#[test]
fn a_remote_lease_beside_an_attached_engine_wins_only_above_it() {
    use VideoTier::{Grid, Low, Main, Thumb};
    let clock = ManualClock::new();
    let ctl = control_at(Main, &clock);
    let long = Duration::from_secs(60);
    let (engine, _) = ctl.hold_lease(VISION_LEASE_HOLDER, Low);
    // Below the engine: it holds the drone at what it needs, not at the base.
    ctl.set_lease("viewer", Thumb, long);
    assert_eq!(outputs(&ctl), (Low, Low));
    ctl.set_lease("viewer", Grid, long);
    assert_eq!(outputs(&ctl), (Grid, Grid));
    ctl.set_lease("viewer", Thumb, long);
    drop(engine);
    assert_eq!(outputs(&ctl), (Thumb, Thumb));
}

#[test]
fn the_engine_is_a_floor_on_the_hotspot_too_and_asks_nothing_of_the_radio() {
    use VideoTier::{Grid, Low, Thumb};
    let ctl = control_at(Low, &ManualClock::new());
    ctl.follow_hotspot(true, Grid);
    let (_engine, _) = ctl.hold_lease(VISION_LEASE_HOLDER, Low);
    assert_eq!(outputs(&ctl), (Grid, Grid));
    ctl.set_lease("fleet-gs", Thumb, Duration::from_secs(60));
    assert_eq!(outputs(&ctl), (Low, Low));
    assert_eq!(ctl.desired().radio, Thumb);
}

#[test]
fn a_lease_raises_the_tier_and_is_listed() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    ctl.set_lease("gcs.op-1", VideoTier::Main, Duration::from_secs(30));
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    assert_eq!(ctl.base_tier(), VideoTier::Thumb);
    assert_eq!(
        ctl.leases(),
        vec![LeaseView {
            holder: "gcs.op-1".to_string(),
            radio: false,
            tier: VideoTier::Main,
            expires_in_s: Some(30.0),
        }]
    );
}

#[test]
fn a_renewal_extends_the_lease_from_the_renewal_time() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    ctl.set_lease("a", VideoTier::Main, Duration::from_secs(30));
    clock.advance(Duration::from_secs(20));
    ctl.set_lease("a", VideoTier::Main, Duration::from_secs(30));
    assert_eq!(ctl.leases()[0].expires_in_s, Some(30.0));
    // Past the first deadline, inside the renewed one.
    clock.advance(Duration::from_secs(20));
    assert!(ctl.sweep_expired_leases().is_none());
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    // The renewed deadline.
    clock.advance(Duration::from_secs(10));
    assert!(ctl.sweep_expired_leases().is_some());
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
}

#[test]
fn expiry_reverts_to_the_base_without_a_further_request() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    let set = ctl.set_lease("a", VideoTier::Main, Duration::from_secs(10));
    clock.advance(Duration::from_secs(9));
    assert!(ctl.sweep_expired_leases().is_none());
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    clock.advance(Duration::from_secs(1));
    let swept = ctl.sweep_expired_leases().expect("the lease expired");
    assert!(swept > set);
    assert_eq!(ctl.desired().generation, swept);
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
    assert!(ctl.leases().is_empty());
}

#[test]
fn a_sweep_with_nothing_expired_publishes_no_generation() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    ctl.set_lease("a", VideoTier::Main, Duration::from_secs(30));
    let before = ctl.desired().generation;
    assert!(ctl.sweep_expired_leases().is_none());
    assert_eq!(ctl.desired().generation, before);
}

#[test]
fn a_release_reverts_and_releasing_an_unknown_holder_is_harmless() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    ctl.set_lease("a", VideoTier::Main, Duration::from_secs(30));
    ctl.set_lease("b", VideoTier::Main, Duration::from_secs(30));
    ctl.release_lease("a");
    // Another holder still claims `main`.
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    ctl.release_lease("b");
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
    ctl.release_lease("never-held");
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
    assert!(ctl.leases().is_empty());
}

#[test]
fn a_plain_set_moves_the_base_under_a_live_lease() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Main, &clock);
    ctl.set_lease("viewer", VideoTier::Main, Duration::from_secs(30));
    // The ground station lowers this drone while an operator is watching it.
    ctl.request_tier(VideoTier::Thumb);
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    assert_eq!(ctl.base_tier(), VideoTier::Thumb);
    // The lease ends: the new base takes over.
    ctl.release_lease("viewer");
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
    // With no lease, a plain set applies directly.
    ctl.request_tier(VideoTier::Main);
    assert_eq!(ctl.desired().tier, VideoTier::Main);
}

#[test]
fn a_held_lease_never_expires_and_drops_with_its_guard() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    let (guard, _) = ctl.hold_lease(VISION_LEASE_HOLDER, VideoTier::Main);
    clock.advance(Duration::from_secs(3600));
    assert!(ctl.sweep_expired_leases().is_none());
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    assert_eq!(
        ctl.leases(),
        vec![LeaseView {
            holder: VISION_LEASE_HOLDER.to_string(),
            radio: false,
            tier: VideoTier::Main,
            expires_in_s: None,
        }]
    );
    drop(guard);
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
    assert!(ctl.leases().is_empty());
}

#[test]
fn an_applied_state_is_stamped_with_the_base_and_the_leases() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    let generation = ctl.set_lease("a", VideoTier::Main, Duration::from_secs(30));
    let stamped = ctl.note_applied(boot_state(VideoTier::Main), generation, true);
    assert_eq!(stamped.tier, VideoTier::Main);
    assert_eq!(stamped.base_tier, VideoTier::Thumb);
    assert_eq!(stamped.leases.len(), 1);
    assert_eq!(ctl.applied().state, stamped);
}

#[tokio::test]
async fn the_expiry_task_reverts_an_abandoned_lease() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Thumb, &clock);
    let _applier = spawn_applier(Arc::clone(&ctl));
    let generation = ctl.set_lease("gone", VideoTier::Main, Duration::from_secs(5));
    let leased = ctl
        .wait_applied(generation, Duration::from_secs(2))
        .await
        .expect("the lease was applied");
    assert_eq!(leased.state.tier, VideoTier::Main);

    // The holder stops renewing.
    clock.advance(Duration::from_secs(6));
    let shutdown = ados_protocol::shutdown::Shutdown::new();
    let task = tokio::spawn(run_lease_expiry(Arc::clone(&ctl), shutdown.clone()));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while ctl.applied().state.tier != VideoTier::Thumb && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let reverted = ctl.applied().state;
    assert_eq!(reverted.tier, VideoTier::Thumb);
    assert!(reverted.leases.is_empty());

    shutdown.trigger();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("the expiry task stops on shutdown")
        .unwrap();
}

#[test]
fn the_highest_live_lease_wins_and_a_lease_can_hold_a_drone_below_its_base() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Grid, &clock);
    ctl.set_lease("link", VideoTier::Low, Duration::from_secs(60));
    assert_eq!(ctl.desired().tier, VideoTier::Low);
    ctl.set_lease("viewer", VideoTier::Main, Duration::from_secs(10));
    ctl.set_lease("probe", VideoTier::Thumb, Duration::from_secs(60));
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    // The highest runs out: the next highest takes over, not the base.
    clock.advance(Duration::from_secs(11));
    assert!(ctl.sweep_expired_leases().is_some());
    assert_eq!(ctl.desired().tier, VideoTier::Low);
    // One holder has one claim: a renewal at another tier replaces it.
    ctl.set_lease("link", VideoTier::Thumb, Duration::from_secs(60));
    assert_eq!(ctl.desired().tier, VideoTier::Thumb);
    ctl.release_lease("link");
    ctl.release_lease("probe");
    assert_eq!(ctl.desired().tier, VideoTier::Grid);
}

#[test]
fn a_claim_on_main_leaves_the_second_output_where_it_is() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Low, &clock);
    ctl.set_lease("viewer", VideoTier::Main, Duration::from_secs(30));
    assert_eq!(ctl.desired().tier, VideoTier::Main);
    assert_eq!(ctl.desired().second_output, VideoTier::Low);
    // A claim it can carry moves it, focused or not.
    ctl.set_lease("wall", VideoTier::Grid, Duration::from_secs(30));
    assert_eq!(ctl.desired().second_output, VideoTier::Grid);
    ctl.release_lease("wall");
    assert_eq!(ctl.desired().second_output, VideoTier::Low);
    // It never runs `main`: that is the other output.
    ctl.request_tier(VideoTier::Main);
    assert_eq!(ctl.desired().second_output, VideoTier::Grid);
}

#[test]
fn the_boot_rule_moves_the_base_only_until_somebody_asks_for_one() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Low, &clock);
    // The drone joins a ground station after the service started.
    assert!(ctl.follow_hotspot(true, VideoTier::Grid));
    assert_eq!(ctl.desired().tier, VideoTier::Grid);
    let settled = ctl.desired().generation;
    assert!(!ctl.follow_hotspot(true, VideoTier::Grid));
    assert_eq!(ctl.desired().generation, settled);
    // A request stands, whatever the boot rule says afterwards.
    ctl.request_tier(VideoTier::Thumb);
    assert!(ctl.follow_hotspot(false, VideoTier::Low));
    assert_eq!(ctl.base_tier(), VideoTier::Thumb);
}

#[test]
fn the_radio_idles_on_the_hotspot_and_takes_the_picture_over_off_it() {
    let clock = ManualClock::new();
    let ctl = control_at(VideoTier::Low, &clock);
    let long = Duration::from_secs(120);
    let tiers = || {
        let d = ctl.desired();
        (d.tier, d.second_output, d.radio)
    };
    ctl.follow_hotspot(true, VideoTier::Grid);
    ctl.set_lease("fleet-gs", VideoTier::Grid, long);
    use VideoTier::{Grid, Low, Main, Thumb};
    assert_eq!(tiers(), (Grid, Grid, Thumb));
    // What the station leases for the radio takes nothing from the hotspot's
    // viewers.
    ctl.set_radio_lease("fleet-gs-radio", Thumb, long);
    assert_eq!(tiers(), (Grid, Grid, Thumb));
    ctl.set_radio_lease("fleet-gs-radio", Low, long);
    assert_eq!(tiers(), (Grid, Grid, Low));

    // The station takes the picture over the radio although the hotspot is there.
    ctl.release_lease("fleet-gs");
    assert_eq!(tiers(), (Low, Low, Low));
    ctl.set_lease("fleet-gs", Grid, long);

    // Out of range: the hotspot's claim ends with it, not when it runs out.
    ctl.set_radio_lease("fleet-gs-radio", Thumb, long);
    ctl.follow_hotspot(false, Low);
    assert_eq!(tiers(), (Thumb, Thumb, Thumb));
    ctl.set_radio_lease("fleet-gs-radio", Low, long);
    assert_eq!(tiers(), (Low, Low, Low));
    // In focus over the radio: the other output stays where it is.
    ctl.set_radio_lease("fleet-gs-radio", Main, long);
    assert_eq!(tiers(), (Main, Low, Main));
    // The station is gone: the drone's own rule.
    clock.advance(long);
    ctl.sweep_expired_leases();
    assert_eq!(tiers(), (Low, Low, Low));
    // Back on the hotspot.
    ctl.follow_hotspot(true, Grid);
    assert_eq!(tiers(), (Grid, Grid, Thumb));
}
