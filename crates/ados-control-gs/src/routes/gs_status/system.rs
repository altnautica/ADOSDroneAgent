//! The `system` sub-block (CPU/RAM/temp/uptime/version).

use super::*;

/// The system snapshot the `/status` route carries: `{cpu_pct, ram_used_mb,
/// ram_total_mb, temp_c, uptime_seconds, agent_version}`.
///
/// CPU / RAM / temperature come from the most-recent hardware snapshots in the
/// logging store (the continuous collector samples them) with a direct host read
/// (`crate::hw_local`) behind them, `uptime_seconds` from `/proc/uptime`, and
/// `agent_version` from the resolved app version.
///
/// A leg neither source supplies is `null`. It used to be `0.0` / `0` — and the
/// durable store ships OFF, so on a stock ground station every one of these read
/// zero: the OLED and the GCS Hardware tab rendered an idle CPU and a 0 MB RAM
/// total as measurements. Same reasoning as `status::derive_health`; the keys
/// stay present so a client cannot mistake an unreported leg for an absent one.
pub(super) async fn system_snapshot(state: &AppState) -> SystemBlock {
    let signals = match state.logd.latest_hw_signals().await {
        Some(s) => Some(s),
        None => {
            let local = ados_control_core::hw_local::collect_signals();
            (!local.is_empty()).then_some(local)
        }
    };
    system_block(
        signals.as_ref(),
        proc_uptime_seconds(),
        &state.agent_version(),
    )
}

/// The `/status` system block. A leg no source supplies is `null`, never a
/// zero.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct SystemBlock {
    pub agent_version: String,
    pub cpu_pct: Option<f64>,
    pub disk_pct: Option<f64>,
    pub ram_total_mb: Option<i64>,
    pub ram_used_mb: Option<i64>,
    pub temp_c: Option<f64>,
    pub uptime_seconds: i64,
}

/// Compose the `system` block from an optional signal map. Pure, so the
/// unreported-leg behaviour is asserted directly instead of through a
/// re-implementation of it.
pub(super) fn system_block(
    signals: Option<&Map<String, Value>>,
    uptime_s: i64,
    version: &str,
) -> SystemBlock {
    let ram = signals.and_then(ram_mb);
    SystemBlock {
        agent_version: version.to_owned(),
        cpu_pct: signals.and_then(|s| signal_num(s, "cpu.util.all")),
        disk_pct: signals.and_then(root_disk_pct),
        ram_total_mb: ram.map(|(_, total)| total),
        ram_used_mb: ram.map(|(used, _)| used),
        temp_c: signals.and_then(|s| signal_num(s, "thermal.primary_c")),
        uptime_seconds: uptime_s,
    }
}

/// Root-filesystem usage in percent (one decimal) from the used + total byte
/// signals. `None` when either signal is absent or the total is not positive.
pub(super) fn root_disk_pct(signals: &Map<String, Value>) -> Option<f64> {
    let total = signal_num(signals, "disk.fs_total_bytes")?;
    let used = signal_num(signals, "disk.fs_used_bytes")?;
    (total > 0.0).then(|| (used.max(0.0) / total * 1000.0).round() / 10.0)
}

/// Used + total RAM in MiB from the total + available byte signals
/// (`(total - available) / 1MiB` used,
/// `total / 1MiB` total). `None` when either byte signal is absent.
pub(super) fn ram_mb(signals: &Map<String, Value>) -> Option<(i64, i64)> {
    let total = signal_num(signals, "mem.total_bytes")?;
    let avail = signal_num(signals, "mem.avail_bytes")?;
    let used_bytes = (total - avail).max(0.0);
    let mib = 1024.0 * 1024.0;
    Some(((used_bytes / mib) as i64, (total / mib) as i64))
}

/// System uptime in whole seconds from `/proc/uptime`, the kernel's own counter.
/// `/proc/uptime`'s first field is the time since boot, truncated to whole
/// seconds. Degrades to `0` when the file is absent (a non-Linux dev host) or
/// unparseable.
pub(super) fn proc_uptime_seconds() -> i64 {
    match std::fs::read_to_string("/proc/uptime") {
        Ok(text) => text
            .split_whitespace()
            .next()
            .and_then(|f| f.parse::<f64>().ok())
            .map(|s| s as i64)
            .unwrap_or(0),
        Err(_) => 0,
    }
}
