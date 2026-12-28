use super::*;
use ados_radio::session_epoch::PlaneEpochs;

/// Build the `wfb_rx -a` aggregator args: combine the fragments arriving on UDP
/// `listen_port` and deliver the decoded stream to the media ingest of `slot`. The
/// aggregator reads only that port, so it takes no interface; this node's own
/// radio reaches it through the [`super::local`] forwarder.
///
/// `link_id` is the transmitting drone's (`link_id(fleet_id, slot)`). The
/// aggregator checks every session against the `channel_id` built from it, so
/// without `-i` it sat on wfb-ng's default link id 0 and accepted no fleet
/// drone's stream. `epoch_floor` refuses sessions below it
/// ([`ados_radio::session_epoch`]).
pub fn aggregate_args(
    listen_port: u16,
    rx_key: &Path,
    (slot, link_id): (u8, u32),
    epoch_floor: u64,
) -> Vec<String> {
    vec![
        "-a".into(),
        listen_port.to_string(),
        "-K".into(),
        rx_key.to_string_lossy().into_owned(),
        "-c".into(),
        "127.0.0.1".into(),
        "-u".into(),
        crate::wfb_rx::video_rx_port(slot).to_string(),
        "-p".into(),
        "0".into(),
        "-e".into(),
        epoch_floor.to_string(),
        "-i".into(),
        link_id.to_string(),
    ]
}

/// The aggregator's stderr log. Its stats go to stdout (read below); stderr
/// carries only diagnostics, and a file never fills the way an unread pipe does.
pub(super) const AGGREGATOR_LOG: &str = "wfb-gs-aggregator.log";

/// Spawn the FEC-combine aggregator in its own process group (setpgid/killpg).
/// stdout is piped: `wfb_rx` prints its per-interval `PKT` stats line there
/// (`vendor/wfb-ng/src/rx.cpp` `Aggregator::dump_stats`, `IPC_MSG` = stdout).
pub(super) fn spawn_aggregator(
    listen_port: u16,
    drone: (u8, u32),
    epoch_floor: u64,
) -> std::io::Result<GroupChild> {
    let rx_key = &ados_link_model::keys::wfb_rx_key();
    let args = aggregate_args(listen_port, rx_key, drone, epoch_floor);
    crate::wfb_rx::spawn_wfb("wfb_rx", &args, StdoutMode::Piped, Some(AGGREGATOR_LOG))
}

/// Resolves once the drone this ground station shows is no longer
/// `current`, so the aggregator can be rebuilt on the new link.
pub(super) async fn wait_for_link_change(current: (u8, u32)) {
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        if crate::selection::shown_video_link() != Some(current) {
            return;
        }
    }
}

/// Parse one aggregator stdout line, or `None` when it is not an 11-field `PKT`
/// stats line (the `RX_ANT` lines and anything else are ignored).
pub fn parse_receiver_stats_line(line: &str) -> Option<AggregatorPkt> {
    let mut cols = line.trim_end().split('\t');
    let _ts = cols.next()?;
    if cols.next()? != "PKT" {
        return None;
    }
    let f: Vec<&str> = cols.next()?.split(':').collect();
    if f.len() != 11 {
        return None;
    }
    Some(AggregatorPkt {
        unique: f[5].parse().ok()?,
        fec_recovered: f[6].parse().ok()?,
        bytes_out: f[10].parse().ok()?,
    })
}

/// Tail the aggregator's stdout, folding its stats into shared state and
/// counting stats lines (the delta counter the stall window checks). The
/// `RX_ANT` lines of an interval are buffered and folded into the per-relay
/// counts when that interval's `PKT` line arrives. An accepted session raises
/// the saved epoch floor. Returns when the pipe
/// closes.
pub(super) async fn tail_aggregator_stats(
    stdout: tokio::process::ChildStdout,
    state: Arc<Mutex<ReceiverState>>,
    lines_seen: Arc<AtomicU64>,
    epochs: PlaneEpochs,
) {
    let mesh_iface = state.lock().await.mesh_iface.clone();
    let mut lines = ados_proc::lines::BoundedLines::new(stdout);
    let mut interval_ant: Vec<String> = Vec::new();
    while let Some(line) = lines.next_line().await {
        if let Some(pkt) = parse_receiver_stats_line(&line) {
            lines_seen.fetch_add(1, Ordering::Relaxed);
            let per_antenna = rx_ant::parse_rx_ant(interval_ant.iter().map(String::as_str));
            interval_ant.clear();
            let per_source = rx_ant::per_source_packets(&per_antenna);
            let arp = rx_ant::read_arp(&mesh_iface);
            let mut s = state.lock().await;
            fold_aggregator_pkt(&mut s, pkt);
            fold_relay_fragments(&mut s, &per_source, &arp);
            fold_local_fragments(&mut s, &per_source);
        } else if rx_ant::parse_rx_ant_line(&line).is_some() {
            interval_ant.push(line);
        } else {
            epochs.on_stats_line(&line).await;
        }
    }
}

/// Watch a started aggregator: mark the receiver up once it has survived its
/// start, and resolve with the reason when it has exited or its stats stream
/// has stayed flat for [`STATS_SILENCE_WINDOW`]. One arm of the supervision
/// select.
pub(super) async fn watch_aggregator(
    proc: &mut GroupChild,
    lines_seen: &AtomicU64,
    state: &Mutex<ReceiverState>,
) -> &'static str {
    let started = Instant::now();
    let mut up = false;
    let mut last = lines_seen.load(Ordering::Relaxed);
    let mut last_advance = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if !proc.is_running() {
            return "exited";
        }
        if !up && started.elapsed() >= crate::forwarder::SETTLE {
            up = true;
            state.lock().await.up = true;
        }
        let now_lines = lines_seen.load(Ordering::Relaxed);
        if now_lines > last {
            last = now_lines;
            last_advance = Instant::now();
        } else if last_advance.elapsed() >= STATS_SILENCE_WINDOW {
            return "stats_silent";
        }
    }
}
