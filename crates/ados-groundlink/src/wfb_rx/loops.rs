//! The receive-plane run loops: the stdout stats reader and the stdout-silence
//! zombie watchdog.
//!
//! `stats_reader_loop` runs once per video receiver. It reads `wfb_rx` stdout
//! line-by-line, feeds the link monitor, and updates the shared counter, the
//! slot's LinkStats and the stdout-liveness stamp on every parsed line. The
//! reader of the shown drone also publishes the ground sidecar, the store event
//! and the metric samples whenever the snapshot they describe has moved (or the
//! re-assert interval is up, so an unchanged link can never age into reading as
//! stale). `zombie_watchdog` terminates the data RX when its per-second stats
//! stream stalls while the process is alive (process-liveness alone is never
//! proof of work).
//!
//! The in-process seams the watchdog and the acquirer read — the valid-decode
//! counter, the shared `LinkStats`, the stdout stamp — are deliberately NOT
//! gated: only the outward publications are, so nothing that decides whether to
//! kill or retune the radio ever sees a coarser picture than it did before.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use tokio::sync::Mutex;

use ados_link_model::config::WfbConfig;
use ados_link_model::link_quality::LinkQualityMonitor;
use ados_protocol::logd::emitter::IngestEmitter;
use ados_protocol::wfb_status::LinkState;
use ados_radio::adapter::AdapterPlan;

use crate::groups::{AirReader, GroupLane};
use crate::watchdog::{Clock, SharedRxHealth, RX_HEALTH_SILENCE_THRESHOLD_S};

use super::adapter_stats::{insert_body, AdapterStatsTracker};
use super::args::RX_HEALTH_POLL_INTERVAL_S;
use super::links::SlotLinks;
use super::seams::{DataRxHandle, SharedValidCounter};
use super::stats::{
    build_gs_stats, json_object_to_fields, GsAdapterInfo, GsChannelTruth, GsRegSnapshot,
};

/// How often the live interface channel is re-read from `iw`, in seconds.
///
/// The netdev's channel moves only when the acquirer retunes it, which is not a
/// per-second event, so re-reading it on every stats line spent a forked process
/// each second to confirm the value already held. The reading stays a real one
/// and is at most this old; a failed read has always been allowed to leave the
/// last-known value standing, so a bounded age was already the contract.
const LIVE_CHANNEL_POLL_INTERVAL_S: f64 = 5.0;

/// How long an UNCHANGED snapshot may go unpublished, in seconds.
///
/// Suppressing a repeat outright is not an option: consumers age the snapshot
/// from its file mtime and its stored event timestamp, and every one of them
/// calls it stale somewhere between ten and thirty seconds. A ground station
/// that is genuinely searching would then read as stale rather than searching,
/// which is a worse answer than the one the repeats were paying for. Re-asserting
/// well inside the tightest of those ceilings keeps every surface truthful while
/// still cutting the idle publish rate five-fold.
const UNCHANGED_REASSERT_INTERVAL_S: f64 = 5.0;

/// Paces the live-channel re-read so a per-second stats stream does not fork
/// `iw` once per second.
struct ChannelPoll {
    last_at: f64,
}

impl ChannelPoll {
    fn new() -> Self {
        // Negative infinity so the very first stats line reads the channel,
        // rather than starting inside a window it never entered.
        Self {
            last_at: f64::NEG_INFINITY,
        }
    }

    /// True when the channel should be re-read at monotonic time `now`.
    ///
    /// Stamped on the attempt, not on success, so a driver that has stopped
    /// answering `iw` is not re-probed every single second.
    fn due(&mut self, now: f64) -> bool {
        if now - self.last_at < LIVE_CHANNEL_POLL_INTERVAL_S {
            return false;
        }
        self.last_at = now;
        true
    }
}

/// Snapshot keys that advance with the clock alone rather than with a new
/// observation of the link: the snapshot's own stamp, and the seconds-since-last
/// valid decode.
///
/// Two snapshots differing only in these describe the same link. They are
/// excluded from the comparison, never from what is written — a published
/// snapshot always carries both freshly, so the body a reader sees is internally
/// consistent: its silence count is as of its own timestamp, not of now.
const CLOCK_ONLY_KEYS: [&str; 2] = ["timestamp", "rx_silent_seconds"];

/// True when two ground-status snapshots report the same link, ignoring the
/// keys that only track the passage of time.
fn snapshots_agree(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    let observed = |m: &serde_json::Map<String, serde_json::Value>| {
        m.keys()
            .filter(|k| !CLOCK_ONLY_KEYS.contains(&k.as_str()))
            .count()
    };
    // Counting both sides catches a key that appeared or vanished, which the
    // one-directional key walk below would read as agreement.
    observed(a) == observed(b)
        && a.iter()
            .filter(|(k, _)| !CLOCK_ONLY_KEYS.contains(&k.as_str()))
            .all(|(k, v)| b.get(k) == Some(v))
}

/// Decides whether a freshly built ground-status snapshot is worth publishing.
///
/// A receive plane with nothing to report still emits a stats line every second,
/// and each one used to rewrite the sidecar and ship an event plus two metric
/// samples describing a link that had not moved. This admits a snapshot when it
/// differs from the last published one, and otherwise at the re-assert interval
/// so no consumer can age it into staleness.
struct PublishGate {
    last: Option<serde_json::Value>,
    last_at: f64,
}

impl PublishGate {
    fn new() -> Self {
        Self {
            last: None,
            last_at: 0.0,
        }
    }

    /// True when `payload` must be published at monotonic time `now`.
    fn admit(&mut self, payload: &serde_json::Value, now: f64) -> bool {
        let unchanged = self
            .last
            .as_ref()
            .map(|prev| snapshots_agree(prev, payload))
            .unwrap_or(false);
        if unchanged && now - self.last_at < UNCHANGED_REASSERT_INTERVAL_S {
            return false;
        }
        self.last = Some(payload.clone());
        self.last_at = now;
        true
    }
}

/// What every stats reader of one generation shares: the counters it feeds and
/// the facts the sidecar carries beside the link block.
pub struct StatsContext {
    /// The radio group the generation runs.
    pub lane: GroupLane,
    /// Valid decodes of every video receiver: proof that the radio sits on the
    /// fleet's channel, whichever drone is heard.
    pub counter: SharedValidCounter,
    pub links: SlotLinks,
    pub clock: Arc<dyn Clock>,
    /// The transmit adapter, whose live channel is reported through `radio`.
    pub interface: String,
    pub radio: Arc<dyn crate::acquire::ChannelSetter>,
    pub channel: u8,
    pub rendezvous: u8,
    pub reg: GsRegSnapshot,
    pub cfg: WfbConfig,
    pub adapter: GsAdapterInfo,
    pub plan: AdapterPlan,
    pub health: SharedRxHealth,
    /// Receivers killed for a silent stats stream.
    pub zombie_kills: Arc<AtomicU32>,
    /// Receivers respawned in place after they exited.
    pub child_restarts: Arc<AtomicU32>,
    pub ingest: IngestEmitter,
    pub aux: crate::aux_consumer::AuxCounters,
}

/// Read the stdout of `slot`'s video receiver line-by-line: feed the link
/// monitor and the per-adapter tracker, save the epoch of every session it
/// accepts, and update the shared counter, the slot's LinkStats and the
/// stdout-liveness stamp. While `slot` is the one its group reports by, hand on
/// the adapter figures; while it is the station's shown drone too, write the
/// ground `wfb-stats.json` sidecar when the snapshot moves. Ends on EOF
/// (process death) or task abort.
pub async fn stats_reader_loop(
    stdout: tokio::process::ChildStdout,
    slot: u8,
    ctx: Arc<StatsContext>,
    last_stdout_at: Arc<Mutex<f64>>,
    epochs: ados_radio::session_epoch::PlaneEpochs,
) {
    let mut lines = ados_proc::lines::BoundedLines::new(stdout);
    let mut mon = LinkQualityMonitor::new();
    let mut adapters = AdapterStatsTracker::new(&ctx.plan);
    let mut air = AirReader::new(ctx.lane.air());
    // Last successfully-read live channel; seeded to the operating channel so a
    // momentary `iw info` failure keeps reporting the last-known live value.
    let mut last_live_channel = ctx.channel;
    let mut channel_poll = ChannelPoll::new();
    let mut gate = PublishGate::new();
    while let Some(line) = lines.next_line().await {
        let now_mono = ctx.clock.monotonic();
        *last_stdout_at.lock().await = now_mono;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        epochs.on_stats_line(line).await;
        adapters.feed_line(line);
        air.feed_line(line);
        let Some(snap) = mon.feed_line(line, &now_iso()) else {
            continue;
        };
        // Per-interval valid-decode count feeds the cumulative counter the
        // watchdog/acquirer poll.
        ctx.counter.add(snap.packets_received);
        // Everything below describes the link its group reports by.
        let Some(served) = ctx
            .links
            .record(slot, snap.clone(), std::time::Instant::now())
        else {
            continue;
        };
        let mut body = adapters.body();
        body.adapters = ctx.lane.exchange_reports(body.adapters);
        // One drone's link is published for the whole station.
        if !served.shown {
            continue;
        }
        // Decoding valid video on the current channel is the received-side proof
        // of a link, and a lock even when no sweep ran. `wfb_rx` prints a PKT
        // line every second even when it hears nothing, so producing stats lines
        // is not: a deaf station reads as searching, with the finer cause (deaf /
        // mis_keyed / jammed) in `snap.link_diag`.
        let channel_locked = snap.packets_received > 0;
        let (state, acquire_state) = if channel_locked {
            (LinkState::Connected, "locked")
        } else {
            (LinkState::Searching, "searching")
        };
        // Truthful channel: read the LIVE interface channel (the acquirer sweep
        // can land it away from the configured/operating channel), with the
        // last-known value held through a transient read failure.
        if channel_poll.due(now_mono) {
            if let Some(live) = ctx.radio.live_channel(&ctx.interface).await {
                last_live_channel = live;
            }
        }
        let mut payload = build_gs_stats(
            &snap,
            &ctx.interface,
            &ctx.adapter,
            GsChannelTruth {
                actual: last_live_channel,
                rendezvous: ctx.rendezvous,
                operating: ctx.channel,
            },
            &ctx.reg,
            &ctx.cfg,
            state,
            acquire_state,
            channel_locked,
            snap.valid_packets_per_s(),
            ctx.health.reacquire_kills(),
            ctx.zombie_kills.load(Ordering::SeqCst),
            ctx.health.silent_seconds().await,
            snap.bitrate_kbps as f64 * 1000.0 / 8.0,
        );
        insert_body(&mut payload, &body);
        if let Some(obj) = payload.as_object_mut() {
            // Which drone the link block describes.
            obj.insert("slot".to_string(), served.slot.into());
            obj.insert("device_id".to_string(), served.device_id.into());
            obj.insert(
                "rx_child_restarts".to_string(),
                ctx.child_restarts.load(Ordering::SeqCst).into(),
            );
            // Every radio group, when there is more than the one the fields
            // above describe.
            if ctx.lane.one_of_several() {
                if let Ok(v) = serde_json::to_value(ctx.lane.board().doc().groups) {
                    obj.insert("radio_groups".to_string(), v);
                }
            }
            // The auxiliary application lane's full tally, under one key. The
            // video counters above describe the video decoder; these describe
            // the separate lane carrying the drone's MAVLink, so a healthy video
            // link with a dead aux lane (or the reverse) is legible instead of
            // reading as one undifferentiated "link". Serialisation of a flat
            // counter struct cannot fail; a null would be a lie about the lane,
            // so the entry is skipped rather than written as one on the
            // impossible branch.
            if let Ok(v) = serde_json::to_value(ctx.aux.snapshot()) {
                obj.insert("aux_lane".to_string(), v);
            }
        }
        // A link that has not moved is not news. The sidecar, the event and the
        // two metric samples all describe this one snapshot, so they are gated
        // together: publishing some of them would leave the series describing an
        // instant the event does not. The cost is resolution in the metric
        // series while nothing is happening — an idle link contributes a flat
        // sample every few seconds instead of every second — and no fabricated
        // sample is ever emitted to fill it.
        if !gate.admit(&payload, now_mono) {
            continue;
        }
        let path = ados_protocol::paths::run_path("wfb-stats");
        if let Err(e) = ados_protocol::sidecar::write_json_atomic(&path, &payload, 0o644) {
            tracing::debug!(error = %e, "ground_wfb_stats_persist_failed");
        }
        // Ship the same body to the logging store as a single full-snapshot event
        // (the durable read source) plus the loss + bitrate samples that round out
        // the link-history series. Best-effort; an absent logging daemon drops
        // these without disturbing receive.
        use ados_protocol::logd::{Fields, Level, Value};
        ctx.ingest.emit_event(
            "link.wfb_status",
            Level::Info,
            json_object_to_fields(&payload),
        );
        let mut tags = Fields::new();
        tags.insert("direction".to_string(), Value::from("uplink"));
        tags.insert("link".to_string(), Value::from("command"));
        ctx.ingest
            .emit_metric("link.loss_percent", snap.loss_percent, tags.clone());
        ctx.ingest
            .emit_metric("link.bitrate_kbps", snap.bitrate_kbps as f64, tags);
    }
}

/// Stdout-silence zombie watchdog: terminate the data RX when its per-second
/// stats stream stalls for `RX_HEALTH_SILENCE_THRESHOLD_S` while the process is
/// alive (process-liveness alone is never proof of work). Returns when it kills
/// once or the process exits.
pub async fn zombie_watchdog(
    rx: Arc<DataRxHandle>,
    last_stdout_at: Arc<Mutex<f64>>,
    clock: Arc<dyn Clock>,
    kills: Arc<AtomicU32>,
) {
    use crate::watchdog::RxProcess;
    // Reset the stamp so we don't carry over silence accumulated while the
    // process spawned; give it a full window to start producing stats.
    *last_stdout_at.lock().await = clock.monotonic();
    while rx.is_running() {
        tokio::time::sleep(std::time::Duration::from_secs_f64(
            RX_HEALTH_POLL_INTERVAL_S,
        ))
        .await;
        let silent_for = clock.monotonic() - *last_stdout_at.lock().await;
        if silent_for >= RX_HEALTH_SILENCE_THRESHOLD_S {
            kills.fetch_add(1, Ordering::SeqCst);
            tracing::warn!(
                silent_seconds = silent_for,
                zombie_kills_total = kills.load(Ordering::SeqCst),
                "ground_wfb_rx_zombie_detected"
            );
            rx.terminate();
            *last_stdout_at.lock().await = clock.monotonic();
            return;
        }
    }
}

/// Current ISO-8601 UTC timestamp for the link-stats `timestamp` field.
fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
