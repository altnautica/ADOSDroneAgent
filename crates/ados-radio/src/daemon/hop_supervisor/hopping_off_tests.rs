//! A ground station that keeps to fixed channels says so in its beacon, and the
//! drone stays on the air instead of scanning for a hop nobody will follow.

use std::sync::atomic::AtomicU32;

use ados_link_model::hop::{build_ground_beacon, derive_pair_key, HOPPING_OFF_FOR};

use super::*;

const HOME: u8 = 149;

/// A radio on a disturbed channel that hears the frames the test sends it.
struct FakeRadio {
    heard: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>>,
    scans: AtomicU32,
}

#[async_trait]
impl ControlPlane for FakeRadio {
    type Port = ();
    fn iface(&self) -> &str {
        "sim0"
    }
    async fn bind_return_port(&self) -> std::io::Result<()> {
        Ok(())
    }
    async fn recv_return(&self, _: &(), buf: &mut [u8]) -> std::io::Result<usize> {
        match self.heard.lock().await.recv().await {
            Some(frame) => {
                buf[..frame.len()].copy_from_slice(&frame);
                Ok(frame.len())
            }
            None => std::future::pending().await,
        }
    }
    async fn send_control(&self, _: &[u8]) {}
    async fn live_channel(&self) -> Option<u8> {
        Some(HOME)
    }
}

#[async_trait]
impl HopRadio for FakeRadio {
    async fn set_channel(&self, _: u8) -> bool {
        true
    }
    async fn respawn_group(&self) -> bool {
        true
    }
    async fn pick_hop_target(&self, current: u8, _: Option<&BTreeSet<u8>>) -> u8 {
        self.scans.fetch_add(1, Ordering::Relaxed);
        current
    }
    async fn restore_monitor_if_needed(&self, _: u8) {}
    fn bind_active(&self) -> bool {
        false
    }
    fn paired(&self) -> bool {
        true
    }
    fn write_sidecar(&self, _: &str, _: &serde_json::Value) {}
}

struct Bench {
    radio: Arc<FakeRadio>,
    air: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    manual: tokio::sync::mpsc::Sender<ManualHopRequest>,
    _tasks: tokio::task::JoinSet<()>,
}

impl Bench {
    /// The real supervisor, periodic hops on, on a link that loses half its
    /// packets at a strong signal.
    fn start() -> Self {
        let (air, heard) = tokio::sync::mpsc::unbounded_channel();
        let (manual, manual_rx) = tokio::sync::mpsc::channel(1);
        let radio = Arc::new(FakeRadio {
            heard: tokio::sync::Mutex::new(heard),
            scans: AtomicU32::new(0),
        });
        let link = Arc::new(tokio::sync::Mutex::new(LinkStats::default()));
        let ctx = HopContext {
            cfg: WfbConfig {
                periodic_hop_enabled: true,
                ..WfbConfig::default()
            },
            pair_key: derive_pair_key(None),
            device_id: "drone-0001".into(),
            link: link.clone(),
            enabled_channels: Arc::default(),
            restart_count: Arc::default(),
            rx_proof: RxProof::new(),
            proof_reference: Instant::now(),
            operating_channel: Arc::new(AtomicU64::new(HOME.into())),
            state: Arc::new(tokio::sync::Mutex::new(HopState::new(HOME))),
            caps: Arc::default(),
        };
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(run_hop_loop(radio.clone(), ctx, manual_rx, Shutdown::new()));
        tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                *link.lock().await = LinkStats {
                    packets_received: 500,
                    loss_percent: 50.0,
                    rssi_dbm: -50.0,
                    measured_at: Some(tokio::time::Instant::now().into_std()),
                    ..LinkStats::default()
                };
            }
        });
        Self {
            radio,
            air,
            manual,
            _tasks: tasks,
        }
    }

    fn beacon(&self, hopping_off: bool, key: &[u8; 32]) {
        let frame = build_ground_beacon("gs-0001", HOME, hopping_off, 1, key);
        self.air.send(frame.to_vec()).unwrap();
    }

    /// Scans in the next `secs` seconds.
    async fn scans_in(&self, secs: u64) -> u32 {
        let before = self.radio.scans.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(secs)).await;
        self.radio.scans.load(Ordering::Relaxed) - before
    }
}

#[tokio::test(start_paused = true)]
async fn a_station_on_fixed_channels_keeps_the_drone_on_the_air() {
    let b = Bench::start();
    let key = derive_pair_key(None);
    for _ in 0..30 {
        b.beacon(true, &key);
        assert_eq!(b.scans_in(10).await, 0);
    }
    let (reply, verdict) = tokio::sync::oneshot::channel();
    let asked = ManualHopRequest {
        channel: 153,
        reply,
    };
    b.manual.send(asked).await.unwrap();
    let reason = "the ground station keeps to fixed channels";
    assert_eq!(verdict.await.unwrap(), HopVerdict::Rejected { reason });

    // One that runs a single channel again says that too.
    b.beacon(false, &key);
    assert!(b.scans_in(60).await > 0);
}

#[tokio::test(start_paused = true)]
async fn what_a_silent_station_said_wears_off() {
    let b = Bench::start();
    b.beacon(true, &derive_pair_key(None));
    assert_eq!(b.scans_in(HOPPING_OFF_FOR.as_secs() - 1).await, 0);
    assert!(b.scans_in(60).await > 0);
}

#[tokio::test(start_paused = true)]
async fn a_station_with_one_channel_and_a_forged_beacon_change_nothing() {
    for forged in [false, true] {
        let b = Bench::start();
        if forged {
            b.beacon(true, &[7; 32]);
        } else {
            b.beacon(false, &derive_pair_key(None));
        }
        assert!(b.scans_in(30).await > 0, "forged: {forged}");
    }
}
