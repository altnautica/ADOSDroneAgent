use super::*;

/// Poll once per interval with `(path bytes, packets delivered this interval)`.
fn run(seq: &[(Option<u64>, u64)]) -> Vec<Verdict> {
    let mut wd = StallWatchdog::new();
    let t0 = Instant::now();
    let mut delivered = 0;
    seq.iter()
        .enumerate()
        .map(|(i, (bytes, packets))| {
            delivered += packets;
            wd.observe(*bytes, delivered, t0 + POLL_INTERVAL * i as u32)
        })
        .collect()
}

#[test]
fn a_flat_counter_while_video_is_delivered_restarts_the_server() {
    // Grows once, then flat for 12 s with video arriving.
    let mut seq = vec![(Some(100), 50), (Some(200), 50)];
    seq.extend(std::iter::repeat_n((Some(200), 50), 6));
    let v = run(&seq);
    assert!(v[..7].iter().all(|v| *v == Verdict::Healthy));
    assert_eq!(v[7], Verdict::Restart);

    // An unreachable API while video flows is also a stall.
    let mut seq = vec![(Some(5), 50)];
    seq.extend(std::iter::repeat_n((None, 50), 6));
    assert_eq!(*run(&seq).last().unwrap(), Verdict::Restart);
}

#[test]
fn a_flat_counter_with_nothing_delivered_is_idle() {
    let seq: Vec<_> = std::iter::repeat_n((Some(0), 0), 30).collect();
    assert!(run(&seq).iter().all(|v| *v == Verdict::Healthy));

    // A poll with nothing delivered restarts the window.
    let mut seq = vec![(Some(10), 50)];
    seq.extend(std::iter::repeat_n((Some(10), 50), 4));
    seq.push((Some(10), 0));
    seq.extend(std::iter::repeat_n((Some(10), 50), 5));
    assert!(run(&seq).iter().all(|v| *v == Verdict::Healthy));
}
