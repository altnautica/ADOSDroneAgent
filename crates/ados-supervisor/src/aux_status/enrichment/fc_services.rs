//! The flight-controller and service-fleet enrichment folds.

use super::*;

/// Fold the FC fields the status snapshot carries in from one bounded read of
/// the state IPC socket: the connected-or-reachable verdict (true for a healthy
/// MSP flight controller too, which never emits the MAVLink heartbeat), whether
/// MAVLink is alive, and the firmware variant and family. On a timeout, absent
/// socket or parse error the fields are omitted.
pub(super) fn fold_fc(obj: &mut Map<String, Value>) {
    let Some(snap) = read_state_snapshot() else {
        return;
    };
    let Some(map) = snap.as_object() else {
        return;
    };
    for (from, to) in [
        ("fc_reachable", "fcReachable"),
        ("mavlink_alive", "mavlinkAlive"),
    ] {
        if let Some(v) = map.get(from).and_then(Value::as_bool) {
            obj.insert(to.to_string(), json!(v));
        }
    }
    if let Some(variant) = map.get("fc_variant").and_then(Value::as_str) {
        if !variant.is_empty() {
            obj.insert("fcVariant".to_string(), json!(variant));
        }
    }
    // ArduPilot vs PX4 is only in the family; "unknown" is not a badge.
    if let Some(firmware) = map.get("fc_firmware").and_then(Value::as_str) {
        if !firmware.is_empty() && firmware != "unknown" {
            obj.insert("fcFirmware".to_string(), json!(firmware));
        }
    }
}

/// Read one state snapshot from the state IPC socket. The state socket replays
/// its last buffer on connect, so a single frame arrives immediately; the read
/// is wall-bounded by [`STATE_READ_TIMEOUT`] so a stalled or absent router never
/// holds the tick. The shared reader auto-detects the state wire form
/// per frame (v1 newline-JSON or v2 length-prefixed msgpack), so this reads a v2
/// snapshot as well — the installer ships v2, and a v1-only read silently yields
/// nothing against it.
#[cfg(unix)]
pub(super) fn read_state_snapshot() -> Option<Value> {
    // The router's vehicle-state socket; `ADOS_STATE_SOCK` overrides it for tests.
    let path = std::env::var_os("ADOS_STATE_SOCK")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(ados_protocol::paths::state_sock);
    let mut stream = UnixStream::connect(&path).ok()?;
    stream.set_read_timeout(Some(STATE_READ_TIMEOUT)).ok()?;

    // One frame off the replayed buffer via the shared blocking reader. Any
    // timeout / clean EOF / framing error collapses to `None` so a stalled or
    // absent router never holds the tick (the same tolerance the byte-loop had).
    read_state_value_blocking(&mut stream).ok().flatten()
}

/// Non-unix hosts have no state socket: the FC fields stay omitted.
#[cfg(not(unix))]
pub(super) fn read_state_snapshot() -> Option<Value> {
    None
}

/// Fold the `ados-*` service fleet in from one `systemctl list-units`. Omits the
/// `services` key when systemctl is absent / errors. Each entry is what
/// `list-units` actually reports (`name`/`status`).
pub(super) fn fold_services(obj: &mut Map<String, Value>) {
    let out = match run_with_timeout(
        "systemctl",
        &[
            "list-units",
            "--type=service",
            "--all",
            "--no-pager",
            "--no-legend",
            "ados-*.service",
        ],
        SYSTEMCTL_TIMEOUT,
    ) {
        Some(o) => o,
        None => return,
    };
    let services = parse_systemctl_units(&out);
    obj.insert("services".to_string(), Value::Array(services));
}

/// Parse `systemctl list-units --no-legend` output into service objects. Columns are `UNIT LOAD ACTIVE SUB DESCRIPTION`; the name is the unit
/// minus `.service` and the status is [`service_status`] of ACTIVE and SUB, in
/// the vocabulary the GCS renders (raw systemd words would all read as
/// unknown). `list-units`
/// carries no per-unit accounting, so `uptimeSeconds`, `memoryMb` and
/// `cpuPercent` are omitted (the receiver declares them optional) rather than
/// asserted as a fabricated `0`. Pure for unit testing.
pub fn parse_systemctl_units(out: &str) -> Vec<Value> {
    let mut services = Vec::new();
    for line in out.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // A failed/dead unit gets a `●`/`*` lead glyph as its own column, which
        // shifts UNIT/LOAD/ACTIVE/SUB by one. Detect it by a column-0 token that
        // is not itself the `.service` unit, then index past it.
        let offset = if cols[0].ends_with(".service") { 0 } else { 1 };
        let unit = match cols.get(offset) {
            Some(u) => u.trim_start_matches(['●', '*']).trim(),
            None => continue,
        };
        if !unit.ends_with(".service") {
            continue;
        }
        // Columns from the unit: UNIT(+0) LOAD(+1) ACTIVE(+2) SUB(+3).
        let (Some(active), Some(sub)) = (cols.get(offset + 2), cols.get(offset + 3)) else {
            continue;
        };
        let name = &unit[..unit.len() - ".service".len()];
        services.push(json!({
            "name": name,
            "status": service_status(active.trim(), sub.trim()),
        }));
    }
    services
}

/// One unit's systemd ACTIVE + SUB state as a GCS service status (`running`,
/// `starting`, `stopped`, `error`, `degraded`). A unit systemd keeps restarting
/// is crash-looping (`error`) whatever its ACTIVE state reads between attempts;
/// an `active` oneshot that ran to completion (`exited`) did its job and is
/// `running`; an ACTIVE state not listed here is `degraded`, never a guessed
/// `stopped`.
pub fn service_status(active: &str, sub: &str) -> &'static str {
    if sub == "auto-restart" {
        return "error";
    }
    match active {
        "active" => "running",
        "activating" | "reloading" => "starting",
        "failed" => "error",
        "inactive" | "deactivating" => "stopped",
        _ => "degraded",
    }
}
