use super::*;

use crate::acquire::ChannelAcquirer;
use std::collections::BTreeSet;
use std::time::Duration;

/// A retune command that never exits, standing in for the wedged RTL driver
/// `rtl_modprobe` exists to recover from. `sleep` is on every host `iw` is
/// not, so the bound is asserted on a dev machine and on the SBC alike.
fn never_exits() -> ados_proc::Cmd {
    ados_proc::Cmd::new("sleep").arg("600")
}

/// Records every `(iface, channel)` call; fails on `fail_on`.
struct Recording {
    calls: std::sync::Mutex<Vec<(String, u8)>>,
    fail_on: &'static str,
}

impl ChannelSetter for Recording {
    fn set_channel<'a>(
        &'a self,
        interface: &'a str,
        channel: u8,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        self.calls
            .lock()
            .unwrap()
            .push((interface.to_string(), channel));
        let ok = interface != self.fail_on;
        Box::pin(async move { ok })
    }
}

#[tokio::test]
async fn a_group_retune_tunes_every_receive_adapter() {
    let inner = Arc::new(Recording {
        calls: std::sync::Mutex::new(Vec::new()),
        fail_on: "wlan3",
    });
    let group: RadioGroup = Arc::new(Mutex::new(vec![
        "wlan1".into(),
        "wlan2".into(),
        "wlan3".into(),
    ]));
    let setter = GroupChannelSetter::new(inner.clone(), group);
    // A failing secondary adapter does not fail the requested retune.
    assert!(setter.set_channel("wlan1", 157).await);
    assert_eq!(
        *inner.calls.lock().unwrap(),
        vec![
            ("wlan1".to_string(), 157),
            ("wlan2".to_string(), 157),
            ("wlan3".to_string(), 157),
        ]
    );
    // The requested interface's own failure is the verdict.
    inner.calls.lock().unwrap().clear();
    assert!(!setter.set_channel("wlan3", 161).await);
    assert_eq!(inner.calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_retune_that_never_returns_is_a_bounded_failure() {
    // Before the bound this future simply never resolved, and both callers —
    // the valid-packet watchdog's channel sweep and the hop follower — parked
    // on it for the rest of the process lifetime. The ground station could
    // then never retune to the channel the drone hopped to, with no exit
    // signal and no restart; recovery took a power cycle or SSH.
    let started = tokio::time::Instant::now();
    let verdict = run_retune_bounded(never_exits(), 149, Duration::from_millis(150)).await;
    assert!(
        !verdict,
        "a retune that never completes must report failure, not hang"
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the bound must resolve well inside the 600 s the child would take"
    );
}

#[tokio::test]
async fn a_wedged_retune_lets_the_sweep_reach_the_next_channel() {
    // The consequence that matters: the acquirer must keep sweeping. The
    // first candidate wedges, so the setter bounds it and reports false; the
    // acquirer moves on and locks the channel the peer is actually on.
    struct WedgeThenSucceed {
        wedge_channel: u8,
        decoding: Arc<AtomicBool>,
        attempts: Arc<Mutex<Vec<u8>>>,
    }
    impl ChannelSetter for WedgeThenSucceed {
        fn set_channel<'a>(
            &'a self,
            _interface: &'a str,
            channel: u8,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            Box::pin(async move {
                self.attempts.lock().await.push(channel);
                if channel == self.wedge_channel {
                    // Exactly what the production setter does with a hung
                    // `iw`: bound it, reap it, report failure.
                    return run_retune_bounded(never_exits(), channel, Duration::from_millis(50))
                        .await;
                }
                // A healthy retune, after which the peer's frames decode.
                self.decoding.store(true, Ordering::SeqCst);
                true
            })
        }
    }

    let counter = SharedValidCounter::new();
    let decoding = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    // The counter advances only once a successful retune landed, so a lock
    // can never be credited to the wedged channel.
    let reader = {
        let counter = counter.clone();
        let decoding = decoding.clone();
        move || {
            if decoding.load(Ordering::SeqCst) {
                counter.add(1);
            }
            counter.get()
        }
    };
    let setter = Arc::new(WedgeThenSucceed {
        wedge_channel: 36,
        decoding: decoding.clone(),
        attempts: attempts.clone(),
    });
    let mut acq = ChannelAcquirer::new(
        "wlan1",
        "custom",
        Arc::new(reader),
        setter,
        0.02,
        1,
        Some(BTreeSet::from([36u8, 40u8])),
    );
    let locked = tokio::time::timeout(Duration::from_secs(10), acq.acquire())
        .await
        .expect("the sweep must not stall on the wedged channel");
    assert_eq!(
        locked,
        Some(40),
        "the sweep must advance past the wedged channel and lock the next one"
    );
    assert_eq!(
        attempts.lock().await.as_slice(),
        &[36, 40],
        "the wedged channel must be tried and abandoned, in order"
    );
}

#[test]
fn shared_counter_accumulates_positive_intervals_only() {
    let c = SharedValidCounter::new();
    assert_eq!(c.get(), 0);
    c.add(5);
    c.add(0); // ignored
    c.add(3);
    assert_eq!(c.get(), 8);
    assert_eq!(c.valid_packets(), 8);
}

#[test]
fn system_clock_is_monotone() {
    let clk = SystemClock::default();
    let a = clk.monotonic();
    let b = clk.monotonic();
    assert!(b >= a);
}

#[test]
fn parse_iface_channel_reads_channel_token() {
    // The live-channel readback the stats loop uses for `actual_channel`.
    let info = "Interface wlan0\n\tifindex 5\n\ttype monitor\n\
                \tchannel 149 (5745 MHz), width: 20 MHz, center1: 5745 MHz\n";
    assert_eq!(parse_iface_channel(info), Some(149));
    let other = "Interface wlan0\n\tchannel 44 (5220 MHz), width: 20 MHz\n";
    assert_eq!(parse_iface_channel(other), Some(44));
}

#[test]
fn parse_iface_channel_no_channel_is_none() {
    assert_eq!(
        parse_iface_channel("Interface wlan0\n\ttype managed\n"),
        None
    );
    assert_eq!(parse_iface_channel(""), None);
    assert_eq!(parse_iface_channel("\tchannel\n"), None);
}
