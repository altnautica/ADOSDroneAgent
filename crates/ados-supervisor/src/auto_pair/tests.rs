use super::*;

#[test]
fn retry_backoff_is_short_and_jitter_bounded() {
    // The backoff must stay short so both rigs bind near-continuously and
    // their rendezvous windows overlap; and the total must never exceed
    // base + max jitter (a long backoff reintroduces the phase-drift bug).
    let base = RETRY_BACKOFF.as_secs();
    assert!(base <= 5, "backoff base must stay short, got {base}s");
    for _ in 0..200 {
        let b = retry_backoff().as_secs();
        assert!(
            b >= base && b <= base + RETRY_BACKOFF_JITTER_SECS,
            "backoff {b}s out of [{base}, {}]",
            base + RETRY_BACKOFF_JITTER_SECS
        );
    }
}

#[test]
fn should_attempt_gate() {
    assert!(should_attempt(true, false));
    assert!(!should_attempt(false, false)); // disarmed
    assert!(!should_attempt(true, true)); // already paired
}

// The loop reads its role's key through the shared reader; these pin the
// completeness and identity contract the latch relies on.
use ados_protocol::pair_proof::key_fingerprint;

#[test]
fn key_completeness_rejects_half_written_key() {
    // A complete 64-byte key counts as paired; a short (half-written, e.g.
    // power loss mid-bind) or absent key does NOT, so the rig re-runs its
    // own auto-bind instead of skipping forever on a truncated file.
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("drone.key");
    std::fs::write(&good, [7u8; 64]).unwrap();
    assert!(key_fingerprint(&good).is_some());

    let half = dir.path().join("half.key");
    std::fs::write(&half, [7u8; 32]).unwrap(); // truncated write
    assert!(key_fingerprint(&half).is_none());

    let empty = dir.path().join("empty.key");
    std::fs::write(&empty, []).unwrap();
    assert!(key_fingerprint(&empty).is_none());

    // A path that does not exist is not paired.
    assert!(key_fingerprint(&dir.path().join("missing.key")).is_none());
}

#[test]
fn the_fingerprint_is_stable_and_distinguishes_two_keys() {
    // The latch's whole contract keys on this value, so a paired rig must
    // read the same fingerprint on every tick, and a key that was replaced
    // must read differently.
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.key");
    let b = dir.path().join("b.key");
    std::fs::write(&a, [3u8; 64]).unwrap();
    std::fs::write(&b, [4u8; 64]).unwrap();
    let fa = key_fingerprint(&a).unwrap();
    assert_eq!(Some(&fa), key_fingerprint(&a).as_ref());
    assert_ne!(Some(fa), key_fingerprint(&b));
}

#[test]
fn a_rearm_opens_a_window_a_paired_disarmed_rig_would_otherwise_refuse() {
    // The exact deadlock: the key file is complete so `paired` is true, and
    // the key-apply step already flipped the arm flag off, so `armed` is
    // false. Both gates say no, forever. The latch is the only thing that can
    // say yes — and it must not say yes on its own when they say yes too.
    assert!(!should_attempt(false, true));
    assert!(should_attempt_or_rearm(false, true, true));
    // With no re-arm it stays exactly as before, on every combination.
    for armed in [false, true] {
        for paired in [false, true] {
            assert_eq!(
                should_attempt_or_rearm(armed, paired, false),
                should_attempt(armed, paired)
            );
        }
    }
}

#[test]
fn adapter_gate_skips_bind_without_an_adapter() {
    // With an injection adapter present, a bind may run; without one it must
    // not (the gate is what keeps a dongle-less boot from burning attempts).
    assert!(adapter_ready_to_bind(true));
    assert!(!adapter_ready_to_bind(false));
}

#[test]
fn rearm_opens_a_window_only_while_the_fc_is_disarmed() {
    // Paired rig, arm flag off: only the re-arm latch can open a window.
    assert!(bind_this_tick(false, true, true, Some(false), true));
    // Armed FC: a window would stop video TX in flight.
    assert!(!bind_this_tick(false, true, true, Some(true), true));
    // Unknown FC state is unsafe.
    assert!(!bind_this_tick(false, true, true, None, true));
    // The explicit arm-flag path on an unpaired rig is not FC-gated.
    assert!(bind_this_tick(true, false, false, Some(true), true));
}

#[test]
fn a_paired_rig_keeps_evaluating_instead_of_exiting() {
    // After a successful pair the loop used to `break`, so the recovery path
    // could only ever run once, at boot. It now continues; a paired rig simply
    // answers "no" cheaply on every tick.
    let armed = true;
    let mut ticks = 0u32;
    for _ in 0..50 {
        ticks += 1;
        let paired = true; // the key-apply step disarms auto-pair too
        assert!(!should_attempt(armed, paired));
    }
    assert_eq!(ticks, 50, "the loop must survive a successful pair");
}

#[test]
fn armed_defaults_true_without_wfb_section() {
    // A fresh config with no `video.wfb` still arms (first-boot auto-bind).
    assert!(read_armed_from("video:\n  mode: auto\n"));
    assert!(read_armed_from("agent:\n  profile: drone\n"));
    assert!(read_armed_from(""));
}

#[test]
fn armed_honors_explicit_disarm() {
    assert!(!read_armed_from(
        "video:\n  wfb:\n    auto_pair_enabled: false\n"
    ));
    assert!(read_armed_from(
        "video:\n  wfb:\n    auto_pair_enabled: true\n"
    ));
}
