//! Tier leases: time-bounded claims on a video tier, composed with the base
//! tier inside [`EncoderControl`].
//!
//! The base tier is what the node runs with no claim on it: the boot tier, or
//! the last plain set (`video.encoder.tier.set`, which is what a ground
//! station's assignment sends). A lease is one holder's claim on one tier:
//!
//! ```text
//! asked for      = the highest live lease   while any lease is live
//!                = the base                 otherwise
//! effective tier = max(asked for, the vision floor)
//! ```
//!
//! A lease made for the radio is a claim on what the long-range radio carries. It
//! raises the drone's tier like any other, and while the drone is on a ground
//! station's hotspot it lowers nothing the hotspot's viewers have a claim on. A
//! station that takes its picture over the radio all the same gives up its claim
//! on the hotspot, and the radio's then stands alone.
//!
//! A lease can therefore also hold a drone below its base: an operator who
//! leases `low` on a `grid` drone gets `low` for as long as nobody claims more.
//!
//! A remote holder renews its lease before it runs out; one that stops
//! renewing (a closed viewer, a dropped link) is dropped by
//! [`run_lease_expiry`] with no further request, and the encoder reverts.
//!
//! A lease with no expiry is internal only, and it is a floor, never a claim
//! that replaces the base: the vision tap holds
//! [`ados_link_model::encoder::VISION_LEASE_HOLDER`] while an engine is
//! attached. It raises a drone that would send the detector too little, and
//! changes nothing on one that already sends more.
//!
//! Every lease change publishes a new desired generation, so the orchestrator
//! re-resolves and republishes the sidecar. It respawns an encoder only when
//! the resolved settings differ from what is live, so a renewal, or a second
//! holder joining at the same tier, touches no process.

use std::collections::BTreeMap;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ados_link_model::encoder::{EncoderState, LeaseView, VideoTier};

use super::EncoderControl;

/// How often [`run_lease_expiry`] drops expired leases.
pub const LEASE_SWEEP_INTERVAL: Duration = Duration::from_secs(1);

/// The monotonic time source lease deadlines are measured against.
pub trait MonotonicClock: Send + Sync {
    fn now(&self) -> Instant;
}

/// [`MonotonicClock`] over [`Instant::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl MonotonicClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// One holder's claim. A deadline of `None` never expires and marks a floor
/// (see [`LeaseTable::floor`]).
#[derive(Debug, Clone, Copy)]
struct Lease {
    tier: VideoTier,
    deadline: Option<Instant>,
    /// On what the radio carries.
    radio: bool,
}

/// The base tier and the live leases, behind [`EncoderControl`]'s lock.
pub(super) struct LeaseTable {
    base: VideoTier,
    /// The base was set by a request, so the boot rule no longer moves it.
    base_requested: bool,
    /// The drone is on the hotspot of the ground station it joined.
    on_hotspot: bool,
    /// Holder to claim.
    leases: BTreeMap<String, Lease>,
    clock: Arc<dyn MonotonicClock>,
}

impl std::fmt::Debug for LeaseTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeaseTable")
            .field("base", &self.base)
            .field("leases", &self.leases)
            .finish_non_exhaustive()
    }
}

impl LeaseTable {
    pub(super) fn new(base: VideoTier, clock: Arc<dyn MonotonicClock>) -> Self {
        Self {
            base,
            base_requested: false,
            on_hotspot: false,
            leases: BTreeMap::new(),
            clock,
        }
    }

    /// Drop every lease whose deadline has passed. True when one was dropped.
    fn sweep(&mut self) -> bool {
        let now = self.clock.now();
        let before = self.leases.len();
        self.leases
            .retain(|_, l| l.deadline.is_none_or(|t| t > now));
        self.leases.len() != before
    }

    /// The highest live claim of those `which` picks. A floor is no claim.
    fn highest(&self, which: impl Fn(&Lease) -> bool) -> Option<VideoTier> {
        let claims = self.leases.values().filter(|l| l.deadline.is_some());
        claims.filter(|l| which(l)).map(|l| l.tier).max()
    }

    /// The least the on-board vision needs while an engine is attached.
    fn floor(&self) -> Option<VideoTier> {
        let floors = self.leases.values().filter(|l| l.deadline.is_none());
        floors.map(|l| l.tier).max()
    }

    /// The highest live lease, else the base, and never below the floor. On the
    /// hotspot a claim for the radio only raises it.
    pub(super) fn effective(&self) -> VideoTier {
        let asked = if self.on_hotspot {
            let pulled = self.highest(|l| !l.radio);
            pulled.unwrap_or(self.unclaimed()).max(self.radio())
        } else {
            self.highest(|_| true).unwrap_or(self.base)
        };
        self.floor().map_or(asked, |floor| asked.max(floor))
    }

    /// What runs on the hotspot with no claim on it there: what the radio is to
    /// carry instead, else the base. A radio that only keeps warm carries
    /// nothing instead.
    fn unclaimed(&self) -> VideoTier {
        let instead = self.highest(|l| l.radio && l.tier > VideoTier::Thumb);
        instead.unwrap_or(self.base)
    }

    /// What the radio carries: next to nothing while the hotspot has the
    /// picture, unless somebody claims more for it, and else the drone's tier.
    pub(super) fn radio(&self) -> VideoTier {
        if self.on_hotspot {
            self.highest(|l| l.radio).unwrap_or(VideoTier::Thumb)
        } else {
            self.effective()
        }
    }

    /// The tier the second output of a dual-encode drone runs at.
    ///
    /// `main` is served by the other output, so a claim on it says nothing
    /// about this one: the highest claim below `main` counts, else the base, and
    /// a base of `main` asks for the best this output carries. Focusing a drone
    /// (a lease on `main`) therefore leaves the picture its other viewers are
    /// watching alone. While somebody pulls this output over the hotspot, a claim
    /// for the radio does not move it. A floor below `main` holds here too; a
    /// floor of `main` is met by the other output.
    pub(super) fn second_output(&self) -> VideoTier {
        let below_main = |l: &Lease| l.tier < VideoTier::Main;
        let asked = if self.on_hotspot {
            let pulled = self.highest(|l| below_main(l) && !l.radio);
            pulled.unwrap_or(self.unclaimed())
        } else {
            self.highest(below_main).unwrap_or(self.base)
        };
        let floor = self.floor().filter(|floor| *floor < VideoTier::Main);
        floor
            .map_or(asked, |floor| asked.max(floor))
            .min(VideoTier::Grid)
    }

    fn views(&self) -> Vec<LeaseView> {
        let now = self.clock.now();
        let remaining = |d: Instant| d.saturating_duration_since(now).as_secs_f64();
        self.leases
            .iter()
            .map(|(holder, lease)| LeaseView {
                holder: holder.clone(),
                radio: lease.radio,
                tier: lease.tier,
                expires_in_s: lease.deadline.map(remaining),
            })
            .collect()
    }
}

/// Releases its lease when dropped, including when the owning task is
/// aborted.
#[derive(Debug)]
pub struct LeaseGuard {
    control: Arc<EncoderControl>,
    holder: &'static str,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.control.release_lease(self.holder);
    }
}

impl EncoderControl {
    fn lock_leases(&self) -> MutexGuard<'_, LeaseTable> {
        self.leases.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Apply `change` to the lease table (after dropping expired leases), then
    /// publish the resulting tiers as a new desired generation.
    pub(super) fn compose(&self, change: impl FnOnce(&mut LeaseTable)) -> u64 {
        let mut table = self.lock_leases();
        table.sweep();
        change(&mut table);
        self.publish(&table)
    }

    fn publish(&self, table: &LeaseTable) -> u64 {
        let (tier, second) = (table.effective(), table.second_output());
        let radio = table.radio();
        self.bump(|d| {
            d.tier = tier;
            d.second_output = second;
            d.radio = radio;
        })
    }

    /// Request a base tier. Returns the generation to wait on. A live lease
    /// keeps the effective tier until it ends.
    pub fn request_tier(&self, tier: VideoTier) -> u64 {
        self.compose(|t| {
            t.base = tier;
            t.base_requested = true;
        })
    }

    /// Follow the drone onto the hotspot and off it, with `base` what the boot
    /// rule now gives. The base moves unless a request has set it since the
    /// service started. True when anything changed.
    ///
    /// Off the hotspot, whatever was pulled over it is pulled no more, so its
    /// claims end at once instead of when they run out: until then the radio
    /// would send what the hotspot asked for. A viewer on another network renews
    /// its claim within seconds.
    pub fn follow_hotspot(&self, on_hotspot: bool, base: VideoTier) -> bool {
        let mut table = self.lock_leases();
        let moves_base = !table.base_requested && table.base != base;
        if !moves_base && table.on_hotspot == on_hotspot {
            return false;
        }
        table.sweep();
        if table.on_hotspot && !on_hotspot {
            table.leases.retain(|_, l| l.radio || l.deadline.is_none());
        }
        table.on_hotspot = on_hotspot;
        if moves_base {
            table.base = base;
        }
        self.publish(&table);
        true
    }

    /// Stamp the base tier and the live leases onto `state`.
    pub(super) fn stamp_leases(&self, mut state: EncoderState) -> EncoderState {
        let table = self.lock_leases();
        state.base_tier = table.base;
        state.leases = table.views();
        state
    }

    /// Create or renew `holder`'s lease on `tier` for `ttl` from now, replacing
    /// whatever that holder claimed before. Returns the generation to wait on.
    pub fn set_lease(&self, holder: &str, tier: VideoTier, ttl: Duration) -> u64 {
        self.lease(holder, tier, Some(ttl), false)
    }

    /// [`Self::set_lease`] on what the radio carries.
    pub fn set_radio_lease(&self, holder: &str, tier: VideoTier, ttl: Duration) -> u64 {
        self.lease(holder, tier, Some(ttl), true)
    }

    fn lease(&self, holder: &str, tier: VideoTier, ttl: Option<Duration>, radio: bool) -> u64 {
        self.compose(|t| {
            let lease = Lease {
                tier,
                deadline: ttl.map(|ttl| t.clock.now() + ttl),
                radio,
            };
            t.leases.insert(holder.to_string(), lease);
        })
    }

    /// Release `holder`'s lease. Releasing an unknown holder is not an error.
    /// Returns the generation to wait on.
    pub fn release_lease(&self, holder: &str) -> u64 {
        self.compose(|t| {
            t.leases.remove(holder);
        })
    }

    /// Hold a floor of `tier`, with no expiry, until the returned guard drops:
    /// the drone runs at least that, and more when the base or a lease asks for
    /// it. Returns the guard and the generation to wait on.
    pub fn hold_lease(
        self: &Arc<Self>,
        holder: &'static str,
        tier: VideoTier,
    ) -> (LeaseGuard, u64) {
        let generation = self.lease(holder, tier, None, false);
        let guard = LeaseGuard {
            control: Arc::clone(self),
            holder,
        };
        (guard, generation)
    }

    /// Drop expired leases and re-resolve. `Some(generation)` when a lease was
    /// dropped; `None` (and no new generation) when nothing had expired.
    pub fn sweep_expired_leases(&self) -> Option<u64> {
        let mut table = self.lock_leases();
        if !table.sweep() {
            return None;
        }
        Some(self.publish(&table))
    }

    /// The base tier: what the node runs with no lease live.
    pub fn base_tier(&self) -> VideoTier {
        self.lock_leases().base
    }

    /// The leases currently held, by holder.
    pub fn leases(&self) -> Vec<LeaseView> {
        self.lock_leases().views()
    }
}

/// Drop expired leases every [`LEASE_SWEEP_INTERVAL`] until `shutdown` fires,
/// so an abandoned lease reverts the encoder without any further request.
pub async fn run_lease_expiry(
    control: Arc<EncoderControl>,
    shutdown: ados_protocol::shutdown::Shutdown,
) {
    let mut tick = tokio::time::interval(LEASE_SWEEP_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.wait() => break,
            _ = tick.tick() => {
                if control.sweep_expired_leases().is_some() {
                    tracing::info!(
                        tier = %control.desired().tier,
                        base_tier = %control.base_tier(),
                        "video_lease_expired"
                    );
                }
            }
        }
    }
}

/// Test helpers shared by the tier, IPC and vision-tap tests.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::MonotonicClock;
    use ados_link_model::encoder::{EncoderState, VideoTier};

    use crate::config::CameraConfig;
    use crate::tier::{main_settings, resolve, EncoderControl};

    /// A clock that moves only when told to.
    #[derive(Debug)]
    pub(crate) struct ManualClock {
        origin: Instant,
        offset_ms: AtomicU64,
    }

    impl ManualClock {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                origin: Instant::now(),
                offset_ms: AtomicU64::new(0),
            })
        }

        pub(crate) fn advance(&self, by: Duration) {
            let ms = by.as_millis() as u64;
            self.offset_ms.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl MonotonicClock for ManualClock {
        fn now(&self) -> Instant {
            self.origin + Duration::from_millis(self.offset_ms.load(Ordering::SeqCst))
        }
    }

    /// A control whose drone boots at `tier`, on the default camera.
    pub(crate) fn control_at(tier: VideoTier) -> Arc<EncoderControl> {
        EncoderControl::new(boot_state(tier))
    }

    /// The state a default single-encoder drone boots `tier` with.
    pub(crate) fn boot_state(tier: VideoTier) -> EncoderState {
        let main = main_settings(&CameraConfig::default());
        EncoderState::new(tier, None, resolve(tier, None, main))
    }

    /// Stand in for the orchestrator: acknowledge every desired change by
    /// resolving it against the default camera config. Subscribes on the
    /// caller's thread so a request issued right after this returns is seen.
    pub(crate) fn spawn_applier(control: Arc<EncoderControl>) -> tokio::task::JoinHandle<()> {
        let mut rx = control.subscribe_desired();
        tokio::spawn(async move {
            let cfg = CameraConfig::default();
            while rx.changed().await.is_ok() {
                let d = *rx.borrow_and_update();
                let s = resolve(d.tier, d.ceiling_kbps, main_settings(&cfg));
                control.note_applied(
                    EncoderState::new(d.tier, d.ceiling_kbps, s),
                    d.generation,
                    true,
                );
            }
        })
    }
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
