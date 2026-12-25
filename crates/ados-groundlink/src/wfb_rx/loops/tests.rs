use super::*;
use serde_json::json;

/// A deaf receive plane's snapshot: nothing decoded, so every observed field
/// reads the same second after second while the two clock fields advance.
fn idle_snapshot(second: u32) -> serde_json::Value {
    json!({
        "state": "searching",
        "link_state": "searching",
        "interface": "wlan1",
        "actual_channel": 149,
        "packets_received": 0,
        "packets_all": 0,
        "bitrate_kbps": 0,
        "loss_percent": 0.0,
        "rssi_dbm": serde_json::Value::Null,
        "rx_silent_seconds": second as f64,
        "timestamp": format!("2026-01-01T00:00:{second:02}Z"),
    })
}

#[test]
fn an_idle_receive_plane_publishes_at_the_re_assert_interval_not_every_second() {
    // A ground station hearing nothing still gets a stats line a second.
    // Only the clock fields move, so the snapshot is not news, and
    // republishing it once a second bought nothing but radio-adjacent I/O.
    let mut gate = PublishGate::new();
    let mut published = 0;
    for second in 0..10u32 {
        if gate.admit(&idle_snapshot(second), second as f64) {
            published += 1;
        }
    }
    // Ten seconds of silence: the first line, then one re-assert per
    // interval. Ungated this is ten.
    assert_eq!(published, 2);
}

#[test]
fn an_unchanged_snapshot_is_still_re_asserted_before_any_consumer_calls_it_stale() {
    // Never republishing would let the sidecar mtime and the stored event
    // age past the ten-second ceiling every consumer treats as stale, so a
    // genuinely-searching node would read as stale. The gap between
    // publishes must stay under that.
    let mut gate = PublishGate::new();
    assert!(gate.admit(&idle_snapshot(0), 0.0));
    let mut last_publish = 0.0;
    let mut widest_gap: f64 = 0.0;
    for tenth in 1..=300u32 {
        let now = f64::from(tenth) / 10.0;
        if gate.admit(&idle_snapshot(tenth), now) {
            widest_gap = widest_gap.max(now - last_publish);
            last_publish = now;
        }
    }
    assert!(
        widest_gap < 10.0,
        "an unchanged link went unpublished for {widest_gap}s, long enough to read as stale"
    );
}

#[test]
fn a_link_that_is_actually_moving_publishes_every_line() {
    // The gate must cost a live link nothing: while packets are arriving no
    // two consecutive snapshots agree, so every line still publishes.
    let mut gate = PublishGate::new();
    let mut published = 0;
    for second in 0..10u32 {
        let mut snap = idle_snapshot(second);
        snap["state"] = json!("connected");
        snap["packets_received"] = json!(600 + second);
        snap["bitrate_kbps"] = json!(4000 + second * 7);
        snap["rssi_dbm"] = json!(-51.0);
        if gate.admit(&snap, second as f64) {
            published += 1;
        }
    }
    assert_eq!(published, 10);
}

#[test]
fn a_single_changed_field_publishes_immediately_rather_than_waiting_for_the_interval() {
    // Change detection must not delay news. A link that goes deaf, or a
    // channel that moves under an acquirer sweep, publishes on the line it
    // happens, not at the next re-assert.
    let mut gate = PublishGate::new();
    assert!(gate.admit(&idle_snapshot(0), 0.0));
    assert!(!gate.admit(&idle_snapshot(1), 1.0));
    let mut moved = idle_snapshot(2);
    moved["actual_channel"] = json!(165);
    assert!(gate.admit(&moved, 2.0));
}

#[test]
fn only_the_clock_fields_are_ignored_when_comparing_snapshots() {
    let a = idle_snapshot(0);
    let b = idle_snapshot(9);
    assert!(
        snapshots_agree(&a, &b),
        "the clock fields alone are ignored"
    );

    // A field appearing or vanishing is a change, not agreement.
    let mut grown = idle_snapshot(0);
    grown["decrypt_errors"] = json!(4);
    assert!(!snapshots_agree(&a, &grown));
    let mut shrunk = idle_snapshot(0);
    shrunk.as_object_mut().unwrap().remove("packets_all");
    assert!(!snapshots_agree(&a, &shrunk));

    // A real observation changing is a change even when it is small.
    let mut nudged = idle_snapshot(0);
    nudged["loss_percent"] = json!(0.1);
    assert!(!snapshots_agree(&a, &nudged));
}

#[test]
fn the_live_channel_is_re_read_on_a_bounded_interval_not_every_stats_line() {
    // The netdev channel moves only when the acquirer retunes it, so the
    // per-second `iw` fork re-read a value that was almost always the one
    // already held.
    let mut poll = ChannelPoll::new();
    let reads = (0..30u32).filter(|s| poll.due(f64::from(*s))).count();
    // Thirty stats lines forked `iw` thirty times; now it is once per
    // interval, starting with the first line so the value is never guessed.
    assert_eq!(reads, 6);
    assert!(
        ChannelPoll::new().due(0.0),
        "the first stats line must read the channel, not assume it"
    );
}
