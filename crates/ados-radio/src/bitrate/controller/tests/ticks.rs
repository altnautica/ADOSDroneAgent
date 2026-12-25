//! Whole control ticks over a fake data plane, on injected clocks.

use super::*;
use crate::bitrate::new_snapshot;
use crate::process::{plane_handle, ApplyCounters, PlaneControl, TxPlaneCounters, TxPlaneTotals};
use crate::watchdog::new_counters;
use ados_link_model::config::WfbConfig;
use ados_link_model::hop::caps::LinkPhy;
use ados_link_model::link_quality::LinkStats;

/// A data plane that applies whatever it is told.
struct FakePlane {
    fec: (u8, u8),
    mcs: u8,
    phy: Option<LinkPhy>,
}

impl Default for FakePlane {
    fn default() -> Self {
        Self {
            fec: (8, 12),
            mcs: 1,
            phy: None,
        }
    }
}

#[async_trait::async_trait]
impl PlaneControl for FakePlane {
    fn data_fec(&self) -> (u8, u8) {
        self.fec
    }
    fn data_mcs(&self) -> u8 {
        self.mcs
    }
    async fn set_fec(&mut self, fec_k: u8, fec_n: u8) -> bool {
        self.fec = (fec_k, fec_n);
        true
    }
    async fn set_mcs(&mut self, mcs: u8) -> bool {
        self.mcs = mcs;
        true
    }
    async fn set_manual_tier(&mut self, _mcs: u8, _fec_k: u8, _fec_n: u8) -> bool {
        unreachable!("the controller never pins a tier")
    }
    async fn apply_tx_power(&self, _dbm: i8, _max_dbm: i8, _unrestricted: bool) -> Option<i8> {
        unreachable!("the controller never sets power")
    }
    fn apply_counters(&self) -> ApplyCounters {
        ApplyCounters::default()
    }
    fn data_stats(&self) -> Arc<TxPlaneCounters> {
        Arc::default()
    }
    fn data_tx_pid(&self) -> Option<u32> {
        None
    }
    fn exited_plane(&mut self) -> Option<&'static str> {
        None
    }
    fn control_progress(&self) -> (TxPlaneTotals, u64) {
        Default::default()
    }
    fn aux_totals(&self) -> TxPlaneTotals {
        TxPlaneTotals::default()
    }
    fn aux_wanted(&self) -> bool {
        false
    }
    fn aux_active(&self) -> bool {
        false
    }
    fn aux_running(&self) -> bool {
        false
    }
    fn aux_exited(&mut self) -> bool {
        false
    }
    async fn open_aux_stream(&mut self, _cfg: &WfbConfig) -> bool {
        false
    }
    async fn close_aux_stream(&mut self) {}
    async fn restart_aux_stream(&mut self) -> bool {
        false
    }
    async fn respawn_group(&mut self, _cfg: &WfbConfig, _link: Arc<Mutex<LinkStats>>) -> bool {
        false
    }
    async fn kill_all(&mut self) {}
    fn data_phy(&self) -> Option<LinkPhy> {
        self.phy
    }
}

/// One radio group's controller, a second of injected time per tick.
struct Group {
    ctrl: BitrateController,
    plane: PlaneHandle,
    snapshot: SnapshotHandle,
    counters: CounterHandle,
    dir: tempfile::TempDir,
    t0: Instant,
    secs: u64,
}

const EPOCH_MS: u64 = 1_800_000_000_000;

impl Group {
    fn new(ladder: &LadderState, plane: FakePlane) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut ctrl = BitrateController::new(ladder.clone(), 5, plane.mcs);
        ctrl.encoder_sock = dir.path().join("absent.sock");
        ctrl.encoder_sidecar = dir.path().join("absent.json");
        ctrl.feedback_sidecar = dir.path().join("link-feedback.json");
        Self {
            ctrl,
            plane: plane_handle(plane),
            snapshot: new_snapshot(&WfbConfig::default()),
            counters: new_counters(),
            dir,
            t0: Instant::now(),
            secs: 0,
        }
    }

    /// Tick `n` times without a new receiver report.
    async fn tick(&mut self, n: u32) {
        for _ in 0..n {
            self.secs += 1;
            let at = TickTime {
                now: self.t0 + Duration::from_secs(self.secs),
                unix_ms: EPOCH_MS + self.secs * 1000,
            };
            self.ctrl
                .tick(&self.plane, &self.snapshot, &self.counters, at)
                .await;
        }
    }

    /// Tick `n` times, each with a fresh report from the receiver.
    async fn tick_reporting(&mut self, n: u32, loss_percent: f64, recovered_percent: f64) {
        let path = self.dir.path().join("link-feedback.json");
        for _ in 0..n {
            let mut report = peer_report(loss_percent, EPOCH_MS + (self.secs + 1) * 1000);
            report.recovered_percent = Some(recovered_percent);
            ados_protocol::link_feedback::write_sidecar_to(&path, &report).unwrap();
            self.tick(1).await;
        }
        // The last report does not speak for the ticks that follow.
        std::fs::remove_file(&path).unwrap();
    }

    async fn tier(&self) -> usize {
        self.snapshot.lock().await.tier_idx
    }

    async fn fec(&self) -> (u8, u8) {
        self.plane.lock().await.data_fec()
    }

    async fn ceiling(&self) -> u32 {
        self.snapshot.lock().await.recommended_bitrate_kbps
    }
}

fn armed() -> LadderState {
    LadderState::new(&WfbConfig::default())
}

/// A radio group that dies on the rescue rung comes back on it: its successor
/// asks for the rescue bitrate from the first tick, and a plane that came up on
/// another FEC ratio is put on the rung's.
#[tokio::test]
async fn a_respawn_on_rescue_stays_on_rescue() {
    let ladder = armed();
    let mut first = Group::new(&ladder, FakePlane::default());
    first.tick_reporting(20, 25.0, 0.0).await;
    assert_eq!(first.tier().await, 3);
    assert_eq!(first.fec().await, (4, 12));
    assert_eq!(first.ceiling().await, 1200);

    let retained = FakePlane {
        fec: first.fec().await,
        ..FakePlane::default()
    };
    for plane in [retained, FakePlane::default()] {
        let mut next = Group::new(&ladder, plane);
        next.tick(1).await;
        assert_eq!(next.tier().await, 3);
        assert_eq!(next.fec().await, (4, 12));
        assert_eq!(next.ceiling().await, 1200);
    }
}

/// Silence from the receiver is not a clean link, however long it lasts.
#[tokio::test]
async fn no_report_holds_the_tier() {
    let mut g = Group::new(&armed(), FakePlane::default());
    g.tick_reporting(10, 25.0, 0.0).await;
    assert_eq!(g.tier().await, 2);
    g.tick(300).await;
    assert_eq!(g.tier().await, 2);
    // Real clean samples climb.
    g.tick_reporting(31, 0.0, 0.0).await;
    assert_eq!(g.tier().await, 1);
}

/// The receiver reports what arrives cleanly; it cannot see what never left.
#[tokio::test]
async fn backpressure_is_a_bad_sample_under_a_clean_report() {
    let mut g = Group::new(&armed(), FakePlane::default());
    g.counters.lock().await.tx_video_backpressured = true;
    g.tick_reporting(5, 0.0, 0.0).await;
    assert_eq!(g.tier().await, 1);
}

/// FEC rebuilding a growing part of the video steps down while the picture is
/// still whole, once: the next rung has the parity for it.
#[tokio::test]
async fn fec_strain_steps_down_before_anything_is_lost() {
    let mut g = Group::new(&armed(), FakePlane::default());
    g.tick_reporting(20, 0.0, 5.0).await;
    assert_eq!(g.tier().await, 0);
    g.tick_reporting(5, 0.0, 12.0).await;
    assert_eq!(g.tier().await, 1);
    assert_eq!(g.fec().await, (8, 14));
    g.tick_reporting(60, 0.0, 12.0).await;
    assert_eq!(g.tier().await, 1);
}

/// The encoder is never asked for more than 60 % of what the live PHY carries
/// after parity.
#[tokio::test]
async fn the_ceiling_fits_the_live_phy() {
    for (width_mhz, kbps) in [(20, 4000), (10, 2600), (5, 1300)] {
        let plane = FakePlane {
            phy: Some(LinkPhy {
                width_mhz,
                ..LinkPhy::BASELINE
            }),
            ..FakePlane::default()
        };
        let mut g = Group::new(&armed(), plane);
        g.tick(1).await;
        assert_eq!(g.ceiling().await, kbps, "{width_mhz} MHz");
    }
}

/// The enable flag is the one the command socket flips, read every tick: a
/// pinned trio stands until the ladder is armed.
#[tokio::test]
async fn an_unarmed_ladder_leaves_the_pinned_trio_alone() {
    let ladder = armed();
    ladder.enabled.store(false, Ordering::Relaxed);
    let pinned = FakePlane {
        fec: (8, 10),
        mcs: 5,
        phy: None,
    };
    let mut g = Group::new(&ladder, pinned);
    g.tick_reporting(20, 25.0, 0.0).await;
    assert_eq!(g.fec().await, (8, 10));
    assert_eq!(g.plane.lock().await.data_mcs(), 5);
    assert!(!g.snapshot.lock().await.adaptive_bitrate_enabled);

    ladder.enabled.store(true, Ordering::Relaxed);
    g.tick(1).await;
    assert_eq!(g.fec().await, (8, 12));
}
