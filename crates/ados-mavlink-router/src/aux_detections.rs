//! The drone's vision boxes on the radio's auxiliary lane.
//!
//! A ground station with no other link to this drone holds a detection-demand
//! lease on the camera it shows, under the owner [`GROUND_RADIO_OWNER`]. While
//! one is live, this task reads the vision engine's broadcast, thins it to five
//! batches a second per camera ([`schedule`]) and radiates the compact form of
//! [`ados_protocol::detections_radio`]. With no such lease it holds no engine
//! connection and sends nothing: nobody is looking, or the ground station reads
//! the boxes over Wi-Fi.
//!
//! It lives beside the MAVLink tee because it spends the same byte budget. Boxes
//! are the lane's lowest priority ([`Priority::Overlay`]): they stop before any
//! telemetry is shed, and a batch that finds no room is dropped, never queued.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ados_protocol::aux_egress::AuxEgress;
use ados_protocol::aux_mux::{AuxChannel, AUX_HEADER_LEN};
use ados_protocol::detections_radio::{RadioEncoder, GROUND_RADIO_OWNER, TABLE_INTERVAL};
use ados_protocol::framebus::{mono_ns, DetectionBatch};
use ados_protocol::ipc::read_length_prefixed;
use ados_protocol::ipc::supervise::RETRY_INTERVAL;
use ados_protocol::local_socket::UnixStream;
use ados_protocol::shutdown::Shutdown;
use ados_protocol::state::STATE_V2_MAX_FRAME;
use ados_protocol::vision_status::VisionStatus;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::aux_tee::{admit, Priority, SharedShaper};

mod schedule;
use schedule::Schedule;

/// How often the demand is read, and the engine's socket tried again. The
/// engine rewrites its status about once a second.
const DEMAND_POLL: Duration = Duration::from_secs(1);

/// Batches read ahead of the schedule, which keeps only the newest anyway.
const READ_AHEAD: usize = 4;

/// Where the boxes come from and where they go.
pub struct DetectionsLane {
    /// The vision engine's detection broadcast.
    pub detections_sock: PathBuf,
    /// The vision engine's status file, which lists the demand leases.
    pub vision_status: PathBuf,
    pub egress: Arc<AuxEgress>,
    /// The byte budget shared with the MAVLink tee.
    pub shaper: SharedShaper,
}

/// Send boxes whenever a ground station wants them, until cancelled.
pub async fn run(lane: DetectionsLane, cancel: Shutdown) {
    let mut sender = Sender::new(lane.egress, lane.shaper);
    let serve = async {
        loop {
            let wanted = wanted_cameras(&lane.vision_status);
            if !wanted.is_empty() {
                if let Ok(engine) = UnixStream::connect(&lane.detections_sock).await {
                    tracing::info!(cameras = ?wanted, "aux_detections_started");
                    sender.tables_wanted = true;
                    stream(engine, wanted, &lane.vision_status, &mut sender).await;
                    tracing::info!(sent = ?sender.sent, "aux_detections_stopped");
                }
            }
            tokio::time::sleep(DEMAND_POLL).await;
        }
    };
    tokio::select! {
        () = serve => {}
        _ = cancel.wait() => {}
    }
}

/// The cameras a ground station wants over the radio now. A status file the
/// engine stopped writing names none.
fn wanted_cameras(vision_status: &Path) -> BTreeSet<String> {
    ados_protocol::sidecar::read_fresh_from::<VisionStatus>(
        vision_status,
        "vision-status",
        SystemTime::now(),
    )
    .fresh()
    .and_then(|s| s.detection)
    .map(|d| {
        d.cameras
            .into_iter()
            .filter(|(_, c)| c.leases.iter().any(|l| l.owner == GROUND_RADIO_OWNER))
            .map(|(id, _)| id)
            .collect()
    })
    .unwrap_or_default()
}

/// Send the wanted cameras' boxes until no camera is wanted or the engine is
/// gone.
async fn stream(
    engine: UnixStream,
    mut wanted: BTreeSet<String>,
    vision_status: &Path,
    sender: &mut Sender,
) {
    let (tx, mut batches) = mpsc::channel(READ_AHEAD);
    // Reading a frame cannot be interrupted half way, so it has its own task.
    // The set ends it when this function returns.
    let mut reader = JoinSet::new();
    reader.spawn(read_batches(engine, tx));
    let mut schedule = Schedule::default();
    let mut demand = tokio::time::interval(DEMAND_POLL);
    demand.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let due = schedule.next_due();
        tokio::select! {
            _ = demand.tick() => {
                wanted = wanted_cameras(vision_status);
                if wanted.is_empty() {
                    return;
                }
                schedule.keep_only(&wanted);
            }
            batch = batches.recv() => match batch {
                Some(batch) if wanted.contains(&batch.camera_id) => {
                    schedule.offer(batch, Instant::now(), now_ms());
                }
                Some(_) => {}
                None => return,
            },
            () = sleep_until(due), if due.is_some() => {}
        }
        for batch in schedule.take_due(Instant::now()) {
            sender.send(&batch).await;
        }
    }
}

async fn sleep_until(due: Option<Instant>) {
    if let Some(at) = due {
        tokio::time::sleep_until(at.into()).await;
    }
}

/// Host monotonic milliseconds, the clock a batch's `ts_ms` is stamped on.
fn now_ms() -> i64 {
    i64::try_from(mono_ns() / 1_000_000).unwrap_or(i64::MAX)
}

async fn read_batches(mut engine: UnixStream, out: mpsc::Sender<DetectionBatch>) {
    while let Ok(Some(body)) = read_length_prefixed(&mut engine, STATE_V2_MAX_FRAME, true).await {
        match DetectionBatch::from_msgpack(&body) {
            Ok(batch) => {
                if out.send(batch).await.is_err() {
                    return;
                }
            }
            Err(error) => tracing::debug!(%error, "aux_detections_batch_unreadable"),
        }
    }
}

/// What has gone out since the service started, for the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Sent {
    batches: u64,
    tables: u64,
    bytes: u64,
    /// Datagrams dropped because the lane's budget had no room for them.
    over_budget: u64,
    /// Datagrams dropped because the lane was not open.
    lane_down: u64,
}

/// Encodes batches and puts them on the lane within the shared budget.
struct Sender {
    egress: Arc<AuxEgress>,
    shaper: SharedShaper,
    encoder: RadioEncoder,
    /// The tables must go out before the next batch.
    tables_wanted: bool,
    /// When the tables are repeated.
    tables_due: Instant,
    /// The lane refused a send: nothing is tried before this.
    closed_until: Option<Instant>,
    sent: Sent,
}

impl Sender {
    fn new(egress: Arc<AuxEgress>, shaper: SharedShaper) -> Self {
        // Any value the previous process did not use will do.
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| (d.as_micros() & 0xFFFF) as u16);
        Self {
            egress,
            shaper,
            encoder: RadioEncoder::new(epoch),
            tables_wanted: true,
            tables_due: Instant::now(),
            closed_until: None,
            sent: Sent::default(),
        }
    }

    async fn send(&mut self, batch: &DetectionBatch) {
        let Some(boxes) = self.encoder.encode(batch) else {
            tracing::debug!(camera = %batch.camera_id, "aux_detections_batch_not_sendable");
            return;
        };
        let changed = self.encoder.take_tables_changed();
        if changed || self.tables_wanted || Instant::now() >= self.tables_due {
            self.tables_wanted = true;
            self.send_tables().await;
        }
        if self.put(&boxes).await {
            self.sent.batches += 1;
        }
    }

    /// Send every table; one that finds no room leaves them all wanted.
    async fn send_tables(&mut self) {
        for table in self.encoder.tables() {
            if !self.put(&table).await {
                return;
            }
            self.sent.tables += 1;
        }
        self.tables_wanted = false;
        self.tables_due = Instant::now() + TABLE_INTERVAL;
    }

    /// Put one datagram on the lane; `false` when it was dropped.
    async fn put(&mut self, payload: &[u8]) -> bool {
        if self.closed_until.is_some_and(|at| Instant::now() < at) {
            self.sent.lane_down += 1;
            return false;
        }
        let cost = AUX_HEADER_LEN + payload.len();
        if !admit(&self.shaper, cost, Priority::Overlay) {
            self.sent.over_budget += 1;
            return false;
        }
        match self.egress.send(AuxChannel::Detections, payload).await {
            Ok(()) => {
                self.closed_until = None;
                self.sent.bytes += cost as u64;
                true
            }
            Err(error) => {
                tracing::debug!(%error, "aux_detections_lane_unavailable");
                self.closed_until = Some(Instant::now() + RETRY_INTERVAL);
                self.sent.lane_down += 1;
                false
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
