use super::*;
use ados_link_model::tiers::DEFAULT_TIERS;
use std::time::Duration;

/// A receiver sample that reports no FEC recovery.
fn at(loss_percent: f64, rssi_dbm: f64) -> Option<LinkSample> {
    Some(LinkSample {
        loss_percent,
        rssi_dbm,
        recovered_percent: None,
    })
}

/// A lossless, strong sample whose FEC rebuilt `recovered` percent.
fn recovering(recovered: f64) -> Option<LinkSample> {
    Some(LinkSample {
        loss_percent: 0.0,
        rssi_dbm: -50.0,
        recovered_percent: Some(recovered),
    })
}

fn ladder(idx: usize) -> Hysteresis {
    Hysteresis::new(&DEFAULT_TIERS, idx)
}

/// Drive `count` ticks at one instant, so cooldowns do not elapse between them,
/// and return every step taken.
fn feed(
    h: &mut Hysteresis,
    sample: Option<LinkSample>,
    backpressured: bool,
    count: u32,
    now: Instant,
) -> Vec<TierAction> {
    (0..count)
        .map(|_| h.decide(sample, backpressured, now))
        .filter(|a| *a != TierAction::Hold)
        .collect()
}

/// The ladder descends in bitrate as it descends in rung — the property the
/// encoder ceiling relies on. A rung that raised the encoder bitrate while
/// also raising FEC would put MORE bytes on a degrading channel.
#[test]
fn ladder_bitrate_falls_monotonically_as_fec_grows() {
    for w in DEFAULT_TIERS.windows(2) {
        assert!(w[1].bitrate_kbps < w[0].bitrate_kbps, "{}", w[1].name);
        assert!(w[1].parity_percent() > w[0].parity_percent());
    }
}

#[test]
fn sustained_loss_steps_down_on_the_fifth_sample() {
    let mut h = ladder(0);
    let now = Instant::now();
    assert!(feed(&mut h, at(10.0, -50.0), false, 4, now).is_empty());
    assert_eq!(h.bad_streak(), 4);
    assert_eq!(h.decide(at(10.0, -50.0), false, now), TierAction::StepDown);
    assert_eq!(h.current_tier_idx(), 1);
    // The streak resets after the step.
    assert_eq!(h.bad_streak(), 0);
}

#[test]
fn weak_rssi_alone_trips_step_down() {
    let mut h = ladder(0);
    let steps = feed(&mut h, at(0.0, -80.0), false, 5, Instant::now());
    assert_eq!(steps, [TierAction::StepDown]);
}

#[test]
fn step_down_respects_cooldown() {
    let mut h = ladder(0);
    let t0 = Instant::now();
    let bad = at(10.0, -50.0);
    assert_eq!(feed(&mut h, bad, false, 5, t0).len(), 1);
    // The streak fills again inside the 5 s cooldown: no step.
    assert!(feed(&mut h, bad, false, 5, t0 + Duration::from_secs(1)).is_empty());
    // Past the cooldown the next bad sample steps; the streak is already full.
    let later = t0 + Duration::from_secs(6);
    assert_eq!(h.decide(bad, false, later), TierAction::StepDown);
    assert_eq!(h.current_tier_idx(), 2);
}

#[test]
fn clean_window_steps_up_on_the_thirtieth_sample() {
    let mut h = ladder(1);
    let now = Instant::now();
    assert!(feed(&mut h, at(0.0, -50.0), false, 29, now).is_empty());
    assert_eq!(h.decide(at(0.0, -50.0), false, now), TierAction::StepUp);
    assert_eq!(h.current_tier_idx(), 0);
}

#[test]
fn the_ladder_stops_at_both_ends() {
    let now = Instant::now();
    let mut top = ladder(0);
    assert!(feed(&mut top, at(0.0, -50.0), false, 40, now).is_empty());
    let mut bottom = ladder(3);
    assert!(feed(&mut bottom, at(50.0, -90.0), true, 10, now).is_empty());
    assert_eq!((top.current_tier_idx(), bottom.current_tier_idx()), (0, 3));
}

#[test]
fn an_intermediate_sample_decays_both_streaks() {
    let mut h = ladder(0);
    let now = Instant::now();
    feed(&mut h, at(10.0, -50.0), false, 2, now);
    // 3% loss on a strong signal is neither bad nor clean.
    assert_eq!(h.decide(at(3.0, -50.0), false, now), TierAction::Hold);
    assert_eq!(h.bad_streak(), 1);
}

#[test]
fn a_bad_sample_zeroes_the_clean_streak() {
    let mut h = ladder(1);
    let now = Instant::now();
    feed(&mut h, at(0.0, -50.0), false, 10, now);
    assert_eq!(h.clean_streak(), 10);
    h.decide(at(10.0, -50.0), false, now);
    assert_eq!((h.clean_streak(), h.bad_streak()), (0, 1));
}

/// With no report from the ground the rung holds however long it lasts and
/// however clear the transmit queue is: a clear queue is not reception.
#[test]
fn no_report_holds_the_tier() {
    let t0 = Instant::now();
    let mut h = ladder(3);
    for s in 0..600u64 {
        let now = t0 + Duration::from_secs(s);
        assert_eq!(h.decide(None, false, now), TierAction::Hold, "t={s}");
    }
    assert_eq!(h.current_tier_idx(), 3);
    // The climb then needs its full run of real samples.
    let now = t0 + Duration::from_secs(600);
    assert!(feed(&mut h, at(0.0, -50.0), false, 29, now).is_empty());
    assert_eq!(h.decide(at(0.0, -50.0), false, now), TierAction::StepUp);
}

#[test]
fn a_missing_report_restarts_the_climb() {
    let mut h = ladder(1);
    let now = Instant::now();
    feed(&mut h, at(0.0, -50.0), false, 29, now);
    h.decide(None, false, now);
    assert!(feed(&mut h, at(0.0, -50.0), false, 29, now).is_empty());
}

/// A backed-up transmit queue is bad whatever the ground says: what never left
/// has no sequence number, so the ground reports a perfect link.
#[test]
fn backpressure_is_bad_under_a_clean_report_and_with_none() {
    for sample in [at(0.0, -50.0), None] {
        let mut h = ladder(0);
        let now = Instant::now();
        let need = STEP_DOWN_REQUIRED_BAD_SAMPLES;
        assert!(feed(&mut h, sample, true, need - 1, now).is_empty());
        assert_eq!(h.decide(sample, true, now), TierAction::StepDown);
        assert_eq!(h.last_action_reason(), "tx_queue_congested");
    }
}

/// FEC rebuilding more and more of the stream steps the ladder down while the
/// delivered loss is still zero.
#[test]
fn a_rising_recovered_ratio_steps_down_before_any_loss() {
    let mut h = ladder(0);
    let t0 = Instant::now();
    let mut stepped_at = None;
    for s in 0..15u32 {
        let now = t0 + Duration::from_secs(u64::from(s));
        if h.decide(recovering(f64::from(s) * 2.0), false, now) == TierAction::StepDown {
            stepped_at = Some(s);
            break;
        }
    }
    // Past a third of the 8/12 parity (11.1%) from t=6, five samples in a row.
    assert_eq!(stepped_at, Some(10));
    assert!(h.last_action_reason().starts_with("fec_recovered="));
}

/// The rung's stronger parity absorbs the same air loss, so a steady ratio
/// settles one rung down instead of walking to rescue, and does not climb back
/// into the strain it left.
#[test]
fn a_steady_recovered_ratio_settles_one_rung_down() {
    let mut h = ladder(0);
    let t0 = Instant::now();
    for s in 0..300u64 {
        h.decide(recovering(12.0), false, t0 + Duration::from_secs(s));
    }
    assert_eq!(h.current_tier_idx(), 1);
}

/// Recovery must cost far more evidence than shedding does, or the loop
/// oscillates across rungs instead of settling.
const _: () = assert!(STEP_UP_REQUIRED_CLEAN_SAMPLES > STEP_DOWN_REQUIRED_BAD_SAMPLES);
