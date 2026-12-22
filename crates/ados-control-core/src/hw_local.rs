//! Local host-hardware collector for hosts whose log store has no fresh sample.
//!
//! When the durable logging daemon (`ados-logd`) runs its store, it samples CPU /
//! memory / disk / thermal and the status routes read those merged signals. The
//! store is off by default, and a workstation host (a Mac, a dev box) never runs
//! it, so `latest_hw_signals()` is `None` and the status surfaces would report zeros.
//! This module fills that gap with a cross-platform `sysinfo` read, shaped as the
//! same `logd` signal map (`mem.total_bytes`, `cpu.util.all`, …) so the existing
//! `derive_system` / `derive_health` mappers consume it unchanged. The board
//! block is derived the same way when no HAL board sidecar is present.
//!
//! Honest by construction: a signal the host cannot supply is omitted
//! (so the mapper degrades it to its documented default) and a board field that
//! is unknown is `null` — never faked. The primary temperature comes from the
//! first readable Linux thermal zone; a host with none (a Mac) emits no
//! `thermal.*` signal and the temperature reads `null`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Map, Value};
use sysinfo::{Disks, System};

use crate::ipc::LogdQueryClient;
use crate::readings::BYTES_PER_MB;
use crate::ttl_cache::TtlCache;

/// How long one host read is reused, so every poller inside the window shares
/// it.
const SIGNALS_TTL: Duration = Duration::from_secs(1);

/// The longest a host read may take before the callers go without it. A disk
/// listing stats every mount, so one hung mount would otherwise hold them all.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// How often the background CPU sampler refreshes the aggregate utilisation.
/// One second sits above sysinfo's minimum CPU update interval, so every
/// published value covers a real measurement window.
const CPU_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// Process-global `System` for the memory and swap reads. CPU is not read from
/// here: it comes from the background sampler so concurrent pollers never
/// shrink each other's measurement window.
fn shared_system() -> &'static Mutex<System> {
    static SYS: OnceLock<Mutex<System>> = OnceLock::new();
    SYS.get_or_init(|| {
        let mut sys = System::new();
        sys.refresh_memory();
        Mutex::new(sys)
    })
}

/// A cached CPU reading: an `f32` stored as its bits. `NaN` bits mean no
/// sample has completed yet, which reads as `None` (unmeasured).
struct CpuSlot(AtomicU32);

impl CpuSlot {
    const fn new() -> Self {
        // f32::NAN.to_bits() is not const-callable on every toolchain, so use
        // the canonical quiet-NaN bit pattern directly.
        Self(AtomicU32::new(0x7fc0_0000))
    }

    fn store(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }

    fn load(&self) -> Option<f32> {
        let v = f32::from_bits(self.0.load(Ordering::Relaxed));
        if v.is_nan() {
            None
        } else {
            Some(v)
        }
    }
}

static CPU_PERCENT: CpuSlot = CpuSlot::new();

/// The CPU sampler, started on first use. Initialisation takes one priming
/// measurement over sysinfo's minimum CPU update interval (a one-time wait of
/// about 200 ms on the first status read), so the first reader already sees
/// a real value. The thread then refreshes a sampler-owned `System` every
/// interval and publishes the aggregate utilisation over that window.
static CPU_SAMPLER: LazyLock<()> = LazyLock::new(|| {
    let mut sys = System::new();
    sys.refresh_cpu_usage();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_cpu_usage();
    CPU_PERCENT.store(sys.global_cpu_usage());
    let spawned = std::thread::Builder::new()
        .name("ados-cpu-sampler".into())
        .spawn(move || loop {
            std::thread::sleep(CPU_SAMPLE_INTERVAL);
            sys.refresh_cpu_usage();
            CPU_PERCENT.store(sys.global_cpu_usage());
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "cpu sampler thread failed to start");
    }
});

/// Aggregate CPU utilisation in percent, as last measured by the 1 s
/// background sampler. Reading never refreshes, so any number of pollers see
/// the same value within one sample interval. `None` only if no measurement
/// could be taken.
pub fn cpu_percent() -> Option<f32> {
    LazyLock::force(&CPU_SAMPLER);
    CPU_PERCENT.load()
}

/// Take the CPU sampler's priming measurement off the first status read. Call
/// once at startup.
pub fn start_cpu_sampler() {
    tokio::task::spawn_blocking(cpu_percent);
}

/// The host's hardware signals: the log store's merged sample when it has one,
/// else the direct read ([`collect_signals_cached`]). `None` when neither
/// source answers.
pub async fn hw_signals(logd: &LogdQueryClient) -> Option<Arc<Map<String, Value>>> {
    if let Some(stored) = logd.latest_hw_signals().await {
        return Some(Arc::new(stored));
    }
    let local = collect_signals_cached().await;
    (!local.is_empty()).then_some(local)
}

/// [`collect_signals`] on the blocking pool, shared for [`SIGNALS_TTL`]. Empty
/// when the read does not finish within [`PROBE_TIMEOUT`]; while such a read is
/// still stuck no other is started, so a hung mount costs one pool thread.
pub async fn collect_signals_cached() -> Arc<Map<String, Value>> {
    static CACHE: TtlCache<Arc<Map<String, Value>>> = TtlCache::new();
    static RUNNING: AtomicBool = AtomicBool::new(false);
    CACHE
        .get_or_compute(SIGNALS_TTL, || bounded_read(&RUNNING, collect_signals))
        .await
}

/// Run `read` on the blocking pool for at most [`PROBE_TIMEOUT`]; `running`
/// stays set while a read that overran is still stuck.
async fn bounded_read(
    running: &'static AtomicBool,
    read: impl FnOnce() -> Map<String, Value> + Send + 'static,
) -> Arc<Map<String, Value>> {
    if running.swap(true, Ordering::AcqRel) {
        return Arc::default();
    }
    let task = tokio::task::spawn_blocking(move || {
        let signals = read();
        running.store(false, Ordering::Release);
        signals
    });
    match tokio::time::timeout(PROBE_TIMEOUT, task).await {
        Ok(Ok(signals)) => Arc::new(signals),
        _ => {
            tracing::warn!("host hardware read did not finish; its readings are unknown");
            Arc::default()
        }
    }
}

/// Collect the host hardware signals as a `logd`-compatible signal map, so the
/// existing `derive_system` / `derive_health` mappers produce their canonical
/// shapes from a host with no logging daemon (a workstation, or an SBC whose
/// log store is off). Emits memory total + available, aggregate CPU once the
/// sampler has a reading, filesystem total + used, swap when available,
/// `thermal.primary_c` when a thermal zone is readable, and `npu.load_pct` on a
/// Rockchip NPU. Blocks on file IO: a route reads [`hw_signals`] instead.
pub fn collect_signals() -> Map<String, Value> {
    let mut signals = Map::new();
    if let Some(cpu) = cpu_percent() {
        signals.insert("cpu.util.all".into(), json!(cpu as f64));
    }
    if let Ok(mut sys) = shared_system().lock() {
        sys.refresh_memory();
        signals.insert("mem.total_bytes".into(), json!(sys.total_memory()));
        signals.insert("mem.avail_bytes".into(), json!(sys.available_memory()));
        signals.insert("mem.swap_total_bytes".into(), json!(sys.total_swap()));
        signals.insert("mem.swap_free_bytes".into(), json!(sys.free_swap()));
    }
    if let Some((total, used)) = root_disk_bytes() {
        signals.insert("disk.fs_total_bytes".into(), json!(total));
        signals.insert("disk.fs_used_bytes".into(), json!(used));
    }
    if let Some(c) = primary_thermal_c(Path::new(THERMAL_ROOT)) {
        signals.insert("thermal.primary_c".into(), json!(c));
    }
    if let Some(load) = std::fs::read_to_string(RKNPU_LOAD)
        .ok()
        .and_then(|t| parse_rknpu_load(&t))
    {
        signals.insert("npu.load_pct".into(), json!(load));
    }
    signals
}

/// Where the Rockchip NPU driver publishes its per-core load.
const RKNPU_LOAD: &str = "/sys/kernel/debug/rknpu/load";

/// The mean of the per-core percentages in an RKNPU load line (`NPU load:
/// Core0: 15%, Core1:  0%,` or `NPU load:  43%,`), clamped to 0-100. `None`
/// when it holds none, so a missing reading never reads as 0.
fn parse_rknpu_load(text: &str) -> Option<f64> {
    // The number that ends each segment before a `%`.
    let loads: Vec<f64> = text
        .split('%')
        .filter_map(|seg| {
            let digits = seg.len() - seg.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            seg[seg.len() - digits..].parse().ok()
        })
        .collect();
    (!loads.is_empty()).then(|| (loads.iter().sum::<f64>() / loads.len() as f64).clamp(0.0, 100.0))
}

/// The Linux thermal class directory.
const THERMAL_ROOT: &str = "/sys/class/thermal";

/// The primary temperature in °C: the lowest-numbered `thermal_zone<N>` under
/// `root` whose `temp` (millidegrees) parses, the same zone the log store
/// reports as primary. `None` when no zone is readable.
fn primary_thermal_c(root: &Path) -> Option<f64> {
    let mut zones: Vec<(u32, std::path::PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let index = name
                .to_str()?
                .strip_prefix("thermal_zone")?
                .parse::<u32>()
                .ok()?;
            Some((index, entry.path()))
        })
        .collect();
    zones.sort_unstable_by_key(|(index, _)| *index);
    zones.into_iter().find_map(|(_, zone)| {
        let text = std::fs::read_to_string(zone.join("temp")).ok()?;
        let milli: i64 = text.trim().parse().ok()?;
        Some(milli as f64 / 1000.0)
    })
}

/// Total + used bytes of the root filesystem. Prefers the volume mounted at `/`;
/// when there is no exact `/` mount it falls back to the largest volume (the boot
/// disk). `None` when no usable disk is enumerated, so the caller omits the disk
/// signals rather than reporting zero capacity.
fn root_disk_bytes() -> Option<(u64, u64)> {
    let disks = Disks::new_with_refreshed_list();
    let root = std::path::Path::new("/");
    let list = disks.list();
    let chosen = list
        .iter()
        .find(|d| d.mount_point() == root)
        .or_else(|| list.iter().max_by_key(|d| d.total_space()))?;
    let total = chosen.total_space();
    if total == 0 {
        return None;
    }
    let avail = chosen.available_space();
    Some((total, total.saturating_sub(avail)))
}

/// The logical CPU count for the `/api/system` `cpu_count` field on a host with
/// no `/proc/cpuinfo` (the macOS / workstation fallback). The online logical core
/// count via `available_parallelism`; `null` when indeterminate (the same null
/// `os.cpu_count()` can return).
pub fn cpu_count_fallback() -> Value {
    match std::thread::available_parallelism() {
        Ok(n) => json!(n.get()),
        Err(_) => Value::Null,
    }
}

/// The host board block, derived from the host when no HAL board sidecar is
/// present (a workstation / Mac, where no detector runs). Mirrors the SBC board
/// dict keys the GCS reads: `name`, `model`, `arch`, `soc`, `vendor`, `ram_mb`,
/// `cpu_cores`. No `tier` — that classifies an SBC capability tier, not a
/// workstation host. The identity is static for the process, so it is resolved
/// once and cached. Unknown fields are `null`.
pub fn host_board() -> Value {
    static BOARD: OnceLock<Value> = OnceLock::new();
    BOARD.get_or_init(probe_host_board).clone()
}

/// Resolve the host board dict once. `arch` is normalised to the SBC vocabulary
/// (`aarch64` → `arm64`); `ram_mb` + `cpu_cores` are cross-platform; `model` /
/// `soc` / `vendor` come from macOS `sysctl` first, degrading to `sysinfo`'s CPU
/// brand/vendor off macOS, and to `null` when unknown. `name` carries the product
/// model id (never the hostname — that can be personal).
fn probe_host_board() -> Value {
    let arch = normalize_arch(std::env::consts::ARCH);
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u64)
        .ok();
    let ram_mb = total_memory_mb();
    let model = host_model();
    let soc = host_soc();
    let vendor = host_vendor(soc.as_deref());
    let name = model.clone();
    json!({
        "name": name,
        "model": model,
        "arch": arch,
        "soc": soc,
        "vendor": vendor,
        "ram_mb": ram_mb,
        "cpu_cores": cpu_cores,
    })
}

/// Total physical memory in MB, or `None` when indeterminate.
fn total_memory_mb() -> Option<u64> {
    let mut sys = System::new();
    sys.refresh_memory();
    let bytes = sys.total_memory();
    if bytes == 0 {
        None
    } else {
        Some(((bytes as f64) / BYTES_PER_MB).round() as u64)
    }
}

/// The board model identifier from macOS `hw.model` (a `Mac<family>,<variant>`
/// style string), else `None`.
fn host_model() -> Option<String> {
    sysctl_string("hw.model")
}

/// The SoC / CPU descriptor: macOS `machdep.cpu.brand_string` (e.g.
/// `Apple M1 Pro`), else the `sysinfo` CPU brand, else `None`.
fn host_soc() -> Option<String> {
    if let Some(s) = sysctl_string("machdep.cpu.brand_string") {
        return Some(s);
    }
    let mut sys = System::new();
    sys.refresh_cpu_all();
    sys.cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The machine vendor: `Apple` on macOS (the box manufacturer regardless of
/// silicon), else inferred from the SoC string or the `sysinfo` CPU vendor id,
/// else `None`.
fn host_vendor(soc: Option<&str>) -> Option<String> {
    if cfg!(target_os = "macos") {
        return Some("Apple".to_string());
    }
    match soc {
        Some(s) if s.contains("Intel") => Some("Intel".to_string()),
        Some(s) if s.contains("AMD") => Some("AMD".to_string()),
        _ => {
            let mut sys = System::new();
            sys.refresh_cpu_all();
            sys.cpus()
                .first()
                .map(|c| c.vendor_id().trim().to_string())
                .filter(|s| !s.is_empty())
        }
    }
}

/// Read a `sysctl -n <key>` string on macOS, or `None` off macOS / on any error /
/// empty output.
#[cfg(target_os = "macos")]
fn sysctl_string(key: &str) -> Option<String> {
    let out = ados_proc::Cmd::new("sysctl")
        .args(["-n", key])
        .run_blocking(std::time::Duration::from_secs(2));
    let s = out.stdout_if_ok()?.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

#[cfg(not(target_os = "macos"))]
fn sysctl_string(_key: &str) -> Option<String> {
    None
}

/// Normalise `std::env::consts::ARCH` to the SBC board vocabulary the GCS reads:
/// `aarch64` → `arm64`; every other arch passes through unchanged.
fn normalize_arch(arch: &str) -> String {
    match arch {
        "aarch64" => "arm64".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_two_calls_10ms_same_value() {
        // A slot that no sampler writes isolates the cache contract from the
        // background tick: reads never refresh, so two reads match exactly.
        let slot = CpuSlot::new();
        assert_eq!(slot.load(), None, "unmeasured reads as None");
        slot.store(37.5);
        let first = slot.load();
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(slot.load(), first);
        assert_eq!(first, Some(37.5));
        // The global sampler publishes a real percentage after its priming read.
        let global = cpu_percent().expect("sampler primed a reading");
        assert!((0.0..=100.0).contains(&global), "got {global}");
    }

    #[test]
    fn the_primary_temperature_is_the_lowest_readable_thermal_zone() {
        let dir = tempfile::tempdir().unwrap();
        let zone = |name: &str, temp: Option<&str>| {
            let z = dir.path().join(name);
            std::fs::create_dir(&z).unwrap();
            if let Some(t) = temp {
                std::fs::write(z.join("temp"), t).unwrap();
            }
        };
        assert_eq!(primary_thermal_c(dir.path()), None);
        zone("cooling_device0", Some("1\n"));
        zone("thermal_zone10", Some("61000\n"));
        zone("thermal_zone2", Some("47500\n"));
        zone("thermal_zone0", None);
        // zone0 has no reading, so the next zone in numeric order (2, not 10) is
        // primary.
        assert_eq!(primary_thermal_c(dir.path()), Some(47.5));
    }

    #[test]
    fn the_npu_load_is_the_mean_of_its_cores() {
        let tri = "NPU load:  Core0: 15%, Core1:  0%, Core2: 30%,\n";
        assert_eq!(parse_rknpu_load(tri), Some(15.0));
        assert_eq!(parse_rknpu_load("NPU load:  43%,\n"), Some(43.0));
        assert_eq!(parse_rknpu_load("NPU load: unknown\n"), None);
    }

    /// A read that hangs is given up on, and no second one is stacked behind
    /// it; once it returns, reads work again.
    #[tokio::test]
    async fn a_hung_host_read_costs_one_thread_and_no_caller() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let one = || Map::from_iter([("k".to_string(), json!(1))]);
        let started = std::time::Instant::now();
        let hung = bounded_read(&RUNNING, move || {
            let _ = held.recv();
            Map::new()
        })
        .await;
        assert!(hung.is_empty());
        assert!(started.elapsed() < PROBE_TIMEOUT * 2);
        assert!(bounded_read(&RUNNING, one).await.is_empty());
        drop(release);
        while RUNNING.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(bounded_read(&RUNNING, one).await["k"], json!(1));
    }

    #[test]
    fn collect_signals_carries_the_essential_resource_keys() {
        // On any real test host sysinfo resolves CPU + memory + a root disk, so the
        // five essentials the resource mapper requires are present and numeric.
        let s = collect_signals();
        for key in [
            "cpu.util.all",
            "mem.total_bytes",
            "mem.avail_bytes",
            "disk.fs_total_bytes",
            "disk.fs_used_bytes",
        ] {
            let v = s.get(key).unwrap_or_else(|| panic!("{key} present"));
            assert!(v.is_number(), "{key} is numeric");
        }
        // Total memory is a positive count, available never exceeds total.
        let total = s["mem.total_bytes"].as_f64().unwrap();
        let avail = s["mem.avail_bytes"].as_f64().unwrap();
        assert!(total > 0.0);
        assert!(avail <= total);
    }

    #[test]
    fn host_board_has_the_sbc_dict_keys_and_no_tier() {
        let b = host_board();
        let obj = b.as_object().expect("board is an object");
        for key in [
            "name",
            "model",
            "arch",
            "soc",
            "vendor",
            "ram_mb",
            "cpu_cores",
        ] {
            assert!(obj.contains_key(key), "{key} present");
        }
        // A workstation host carries no SBC capability tier.
        assert!(!obj.contains_key("tier"));
        // arch + cpu_cores + ram_mb are always resolvable on a test host.
        assert!(b["arch"].is_string());
        assert!(b["cpu_cores"].as_u64().map(|n| n > 0).unwrap_or(false));
        assert!(b["ram_mb"].as_u64().map(|n| n > 0).unwrap_or(false));
    }

    #[test]
    fn normalize_arch_maps_aarch64_to_arm64() {
        assert_eq!(normalize_arch("aarch64"), "arm64");
        assert_eq!(normalize_arch("x86_64"), "x86_64");
        assert_eq!(normalize_arch("riscv64"), "riscv64");
    }

    #[test]
    fn cpu_count_fallback_is_a_positive_integer() {
        let v = cpu_count_fallback();
        assert!(v.as_u64().map(|n| n > 0).unwrap_or(false));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_vendor_is_apple() {
        assert_eq!(host_vendor(Some("Apple M1 Pro")), Some("Apple".to_string()));
    }
}
