//! `GET /api/system` — CPU / memory / swap / disk / temperature snapshot.
//!
//! The primary source is the durable logging store's merged hardware snapshot
//! (the one
//! Rust collector), mapped to the canonical resource fields. The native front
//! has no `psutil`, so when the store is unreachable or missing an essential
//! field it returns the most-degraded null shape rather than a live read — the
//! same store-first /
//! degrade-in-place contract the consolidated `/api/status/full` resources
//! block follows. The live numeric readings are masked in the conformance diff;
//! the stable scalars (`cpu_count`, the `*_total_*` capacities) are the
//! contract.

use std::collections::BTreeMap;

use axum::extract::State;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{json, Map, Value};

use ados_control_core::state::AppState;

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;
const BYTES_PER_GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// `GET /api/system`: the host resource snapshot. Every reading is null in the
/// degraded shape, which alone carries `available: false`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SystemResources {
    pub cpu_percent: Option<f64>,
    #[schemars(with = "Option<u64>")]
    pub cpu_count: Value,
    pub memory_total_mb: Option<i64>,
    pub memory_used_mb: Option<i64>,
    pub memory_available_mb: Option<i64>,
    pub memory_cache_mb: Option<i64>,
    pub memory_percent: Option<f64>,
    pub swap_total_mb: Option<i64>,
    pub swap_used_mb: Option<i64>,
    pub swap_percent: Option<f64>,
    pub disk_total_gb: Option<f64>,
    pub disk_used_gb: Option<f64>,
    pub disk_percent: Option<f64>,
    /// Degrees C per sensor, keyed by sensor name.
    #[schemars(with = "BTreeMap<String, f64>")]
    pub temperatures: Value,
    /// `false` on the degraded shape; absent when the readings are real.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
}

/// `GET /api/system`. Guaranteed 200: degrades to the null shape rather than a
/// 500 when neither the store nor the host read yields a usable snapshot.
///
/// The store's merged snapshot is the source on an SBC (its collector runs). When
/// the store is unreachable — the workstation / macOS path, where `ados-logd` is
/// not the running collector — it falls back to a direct host read (`hw_local`)
/// shaped as the same signal map, so the surface reports real numbers instead of
/// the all-zero default. Only when both are empty does it serve the degraded shape.
pub async fn get_system_resources(State(state): State<AppState>) -> Json<SystemResources> {
    let signals = match state.logd.latest_hw_signals().await {
        Some(s) => s,
        None => ados_control_core::hw_local::collect_signals(),
    };
    Json(derive_system(&signals).unwrap_or_else(degraded))
}

/// Map merged hardware signals to the `/api/system` 14-field shape, or `None`
/// when an essential field is missing (memory total + available, aggregate CPU,
/// filesystem total + used — the same essential set as `derive_resources`).
fn derive_system(signals: &Map<String, Value>) -> Option<SystemResources> {
    let total = signal_num(signals, "mem.total_bytes")?;
    let avail = signal_num(signals, "mem.avail_bytes")?;
    let cpu = signal_num(signals, "cpu.util.all")?;
    let disk_total = signal_num(signals, "disk.fs_total_bytes")?;
    let disk_used = signal_num(signals, "disk.fs_used_bytes")?;

    let used = (total - avail).max(0.0);
    let swap_total = signal_num(signals, "mem.swap_total_bytes").unwrap_or(0.0);
    let swap_free = signal_num(signals, "mem.swap_free_bytes").unwrap_or(0.0);
    let swap_used = (swap_total - swap_free).max(0.0);
    let cache = signal_num(signals, "mem.cache_bytes").unwrap_or(0.0);

    let memory_percent = if total > 0.0 {
        round1(used / total * 100.0)
    } else {
        0.0
    };
    let swap_percent = if swap_total > 0.0 {
        round1(swap_used / swap_total * 100.0)
    } else {
        0.0
    };
    let disk_percent = if disk_total > 0.0 {
        round1(disk_used / disk_total * 100.0)
    } else {
        0.0
    };

    Some(SystemResources {
        cpu_percent: Some(round1(cpu)),
        cpu_count: cpu_count(),
        memory_total_mb: Some(round_int(total / BYTES_PER_MB)),
        memory_used_mb: Some(round_int(used / BYTES_PER_MB)),
        memory_available_mb: Some(round_int(avail / BYTES_PER_MB)),
        memory_cache_mb: Some(round_int(cache / BYTES_PER_MB)),
        memory_percent: Some(memory_percent),
        swap_total_mb: Some(round_int(swap_total / BYTES_PER_MB)),
        swap_used_mb: Some(round_int(swap_used / BYTES_PER_MB)),
        swap_percent: Some(swap_percent),
        disk_total_gb: Some(round1(disk_total / BYTES_PER_GB)),
        disk_used_gb: Some(round1(disk_used / BYTES_PER_GB)),
        disk_percent: Some(disk_percent),
        temperatures: temperatures(signals, std::path::Path::new(THERMAL_ROOT)),
        available: None,
    })
}

/// The per-sensor temperature map, built from the `thermal.<sensor>_c` signals:
/// every `thermal.*_c` key EXCEPT
/// `thermal.primary_c` (a duplicate of the first zone, surfaced separately),
/// keyed by the sensor sub-name. A `bool` is excluded (a JSON bool is not a
/// number).
///
/// The store is off by default, and the host read carries only the primary
/// zone, so with no per-sensor signals the map is read straight from the
/// kernel's thermal zones under `thermal_root` (see [`thermal_zones`]).
fn temperatures(signals: &Map<String, Value>, thermal_root: &std::path::Path) -> Value {
    let mut temps = Map::new();
    for (key, value) in signals {
        if !(key.starts_with("thermal.") && key.ends_with("_c")) {
            continue;
        }
        if key == "thermal.primary_c" {
            continue;
        }
        if let Value::Number(n) = value {
            if let Some(f) = n.as_f64() {
                let name = &key["thermal.".len()..key.len() - "_c".len()];
                temps.insert(name.to_string(), json!(f));
            }
        }
    }
    if temps.is_empty() {
        temps = thermal_zones(thermal_root);
    }
    Value::Object(temps)
}

/// The Linux thermal class directory.
const THERMAL_ROOT: &str = "/sys/class/thermal";

/// Every readable `thermal_zone<N>` under `root` in °C, keyed by the zone's
/// `type` (`cpu-thermal`, …) with `-`/` ` folded to `_`, else `zone<N>`. Empty
/// when no zone is readable.
fn thermal_zones(root: &std::path::Path) -> Map<String, Value> {
    let mut out = Map::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    let mut zones: Vec<(u32, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let index = e
                .file_name()
                .to_str()?
                .strip_prefix("thermal_zone")?
                .parse::<u32>()
                .ok()?;
            Some((index, e.path()))
        })
        .collect();
    zones.sort_unstable_by_key(|(i, _)| *i);
    for (index, zone) in zones {
        let Some(milli) = std::fs::read_to_string(zone.join("temp"))
            .ok()
            .and_then(|t| t.trim().parse::<i64>().ok())
        else {
            continue;
        };
        let name = std::fs::read_to_string(zone.join("type"))
            .ok()
            .map(|t| t.trim().replace(['-', ' '], "_"))
            .filter(|t| !t.is_empty() && !out.contains_key(t))
            .unwrap_or_else(|| format!("zone{index}"));
        out.insert(name, json!(milli as f64 / 1000.0));
    }
    out
}

/// The most-degraded shape (store down
/// AND no psutil). All fields null + `available: false` so the dashboard renders
/// "—" rather than misleading zeros. The native reaches this only when the store
/// is unreachable (it has no psutil to fall back to).
fn degraded() -> SystemResources {
    SystemResources {
        cpu_percent: None,
        cpu_count: Value::Null,
        memory_total_mb: None,
        memory_used_mb: None,
        memory_available_mb: None,
        memory_cache_mb: None,
        memory_percent: None,
        swap_total_mb: None,
        swap_used_mb: None,
        swap_percent: None,
        disk_total_gb: None,
        disk_used_gb: None,
        disk_percent: None,
        temperatures: Value::Object(Map::new()),
        available: Some(false),
    }
}

/// The logical CPU count: the total online
/// logical CPUs (NOT affinity-limited), read by counting `processor` records in
/// `/proc/cpuinfo`. On a host with no `/proc/cpuinfo` (macOS / a workstation) it
/// falls back to the host's online logical core count; `Value::Null` only when
/// the count is genuinely indeterminate, the same null `os.cpu_count()` can return.
fn cpu_count() -> Value {
    match std::fs::read_to_string("/proc/cpuinfo") {
        Ok(text) => {
            let n = text.lines().filter(|l| l.starts_with("processor")).count();
            if n > 0 {
                json!(n)
            } else {
                ados_control_core::hw_local::cpu_count_fallback()
            }
        }
        Err(_) => ados_control_core::hw_local::cpu_count_fallback(),
    }
}

/// A numeric signal value, or `None` if absent / non-numeric (a JSON `bool` is
/// not a `Number`, so it is excluded).
fn signal_num(signals: &Map<String, Value>, key: &str) -> Option<f64> {
    match signals.get(key) {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

/// Round to one decimal place.
fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Round to the nearest integer with round-half-to-even (banker's rounding),
/// the rounding the MB conversions use on the wire.
fn round_int(v: f64) -> i64 {
    let floor = v.floor();
    let diff = v - floor;
    let rounded = if diff < 0.5 {
        floor
    } else if diff > 0.5 {
        floor + 1.0
    } else {
        let f = floor as i64;
        if f % 2 == 0 {
            floor
        } else {
            floor + 1.0
        }
    };
    rounded as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no per-sensor store signals (the store is off by default), the
    /// temperatures come straight from the kernel's thermal zones.
    #[test]
    fn temperatures_fall_back_to_the_thermal_zones() {
        let dir = tempfile::tempdir().unwrap();
        let zone = |name: &str, kind: Option<&str>, temp: &str| {
            let z = dir.path().join(name);
            std::fs::create_dir_all(&z).unwrap();
            std::fs::write(z.join("temp"), temp).unwrap();
            if let Some(k) = kind {
                std::fs::write(z.join("type"), k).unwrap();
            }
        };
        zone("thermal_zone0", Some("cpu-thermal\n"), "41500\n");
        zone("thermal_zone1", None, "38000\n");
        let only_primary = signals(&[("thermal.primary_c", 41.8)]);
        let temps = temperatures(&only_primary, dir.path());
        assert_eq!(temps, json!({"cpu_thermal": 41.5, "zone1": 38.0}));

        // Store signals win when present.
        let store = signals(&[("thermal.soc_c", 50.0)]);
        assert_eq!(temperatures(&store, dir.path()), json!({"soc": 50.0}));
    }

    fn signals(pairs: &[(&str, f64)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect()
    }

    #[test]
    fn the_host_read_alone_produces_a_usable_body() {
        // The store now ships OFF by default, so this is no longer the rare
        // path a late-starting daemon takes for a few seconds at boot — it is
        // the ONLY path on most nodes, forever. `derive_system` returns `None`
        // if any essential signal is missing, and the route then serves the
        // degraded all-null shape, so a gap here would leave every CPU, memory
        // and disk reading blank on a normally-configured box.
        //
        // Assert against the real host read rather than a fixture: a fixture
        // would prove the mapping and say nothing about whether the fallback
        // actually populates the fields the mapping needs.
        let signals = ados_control_core::hw_local::collect_signals();
        let body = derive_system(&signals)
            .expect("the direct host read must satisfy the essential signal set");
        let body = serde_json::to_value(body).unwrap();
        for field in ["memory_total_mb", "cpu_percent", "disk_total_gb"] {
            assert!(
                body.get(field).is_some_and(|v| !v.is_null()),
                "{field} is missing from the store-less body: {body}"
            );
        }
    }

    #[test]
    fn derives_the_full_shape_from_signals() {
        let s = signals(&[
            ("mem.total_bytes", 4.0 * BYTES_PER_GB),
            ("mem.avail_bytes", 1.0 * BYTES_PER_GB),
            ("cpu.util.all", 12.34),
            ("disk.fs_total_bytes", 32.0 * BYTES_PER_GB),
            ("disk.fs_used_bytes", 8.0 * BYTES_PER_GB),
            ("mem.swap_total_bytes", 1.0 * BYTES_PER_GB),
            ("mem.swap_free_bytes", 0.5 * BYTES_PER_GB),
            ("mem.cache_bytes", 0.5 * BYTES_PER_GB),
            ("thermal.cpu_thermal_c", 47.5),
            ("thermal.primary_c", 47.5),
        ]);
        let v = serde_json::to_value(derive_system(&s).expect("essentials present")).unwrap();
        assert_eq!(v["cpu_percent"], json!(12.3));
        assert_eq!(v["memory_total_mb"], json!(4096));
        assert_eq!(v["memory_used_mb"], json!(3072));
        assert_eq!(v["memory_available_mb"], json!(1024));
        assert_eq!(v["disk_total_gb"], json!(32.0));
        assert_eq!(v["disk_used_gb"], json!(8.0));
        assert_eq!(v["disk_percent"], json!(25.0));
        assert_eq!(v["swap_percent"], json!(50.0));
        // primary is surfaced separately, so it is NOT in the per-sensor map.
        assert_eq!(v["temperatures"], json!({"cpu_thermal": 47.5}));
        // cpu_count is read from the host; just assert the key exists.
        assert!(v.get("cpu_count").is_some());
    }

    #[test]
    fn missing_an_essential_returns_none() {
        // No CPU signal → None (the route then serves the degraded shape).
        let s = signals(&[
            ("mem.total_bytes", BYTES_PER_GB),
            ("mem.avail_bytes", BYTES_PER_GB),
            ("disk.fs_total_bytes", BYTES_PER_GB),
            ("disk.fs_used_bytes", 0.0),
        ]);
        assert!(derive_system(&s).is_none());
    }

    #[test]
    fn degraded_shape_is_all_null_plus_available_false() {
        let d = serde_json::to_value(degraded()).unwrap();
        assert_eq!(d["cpu_percent"], Value::Null);
        assert_eq!(d["available"], json!(false));
        assert_eq!(d["temperatures"], json!({}));
    }

    #[test]
    fn round_int_is_banker_s_rounding() {
        assert_eq!(round_int(0.5), 0); // ties to even
        assert_eq!(round_int(1.5), 2);
        assert_eq!(round_int(2.5), 2);
        assert_eq!(round_int(2.4), 2);
    }
}
