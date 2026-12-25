//! Every path the agent's code names is inside the sandbox of the unit that
//! runs it.
//!
//! `ProtectSystem=strict` makes the whole file system read-only except the
//! unit's `ReadWritePaths=`, and a write outside them fails at run time only,
//! on a real node: a Wi-Fi join, the tether's DHCP server and the shared-uplink
//! firewall rules were all broken that way. So this reads the unit files and
//! the path literals in the code they run. A new path outside the sandbox fails
//! here until the unit grants it, or until it is listed as one the code only
//! reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ados_protocol::paths::{SIDECARS, SOCKETS};

/// One sandboxed unit.
struct Unit {
    /// The unit, without `.service`.
    name: &'static str,
    /// Its name as a writer in the runtime path registry; empty for none.
    writer: &'static str,
    /// The source directories whose code it runs.
    sources: &'static [&'static str],
    /// The paths outside its sandbox that code names without writing to them.
    reads: &'static [&'static str],
}

const GROUNDLINK: &[&str] = &["crates/ados-groundlink/src"];
const NPU_SIDECAR: &[&str] = &["src/ados/services/vision"];

const fn unit(
    name: &'static str,
    writer: &'static str,
    sources: &'static [&'static str],
    reads: &'static [&'static str],
) -> Unit {
    Unit {
        name,
        writer,
        sources,
        reads,
    }
}

const UNITS: &[Unit] = &[
    unit(
        "ados-api",
        "ados-api",
        &[
            "src/ados/api",
            "src/ados/core",
            "src/ados/hal",
            "src/ados/services/api",
            "src/ados/setup",
        ],
        &[
            // Radio keys: presence and fingerprint.
            "/etc/drone.key",
            "/etc/gs.key",
            // Programs and scripts it runs, in their own transient units.
            "/opt/ados/bin/ados-control",
            "/opt/ados/bin/ados-supervisor",
            "/opt/ados/source",
            "/usr/local/share/ados/scripts/drivers",
            // Listed.
            "/opt/ados/models/vision",
            "/var/log/ados",
        ],
    ),
    unit(
        "ados-batman",
        "ados-groundlink",
        GROUNDLINK,
        // The pairing and fleet state of the daemon modes; the mesh bring-up
        // mode this unit runs touches neither.
        &["/var/lib/ados/fleet.json", "/var/lib/ados/setup-complete"],
    ),
    unit(
        "ados-clock",
        "ados-clock",
        &["crates/ados-clock-service/src"],
        // chrony's own socket, connected to.
        &["/run/chrony.ados.sock"],
    ),
    unit(
        "ados-control",
        "ados-control",
        &[
            "crates/ados-control/src",
            "crates/ados-control-core/src",
            "crates/ados-control-flight/src",
            "crates/ados-control-gs/src",
            "crates/ados-control-plugins/src",
            "crates/ados-vision-models/src",
            "crates/ados-net/src",
            "crates/ados-groundlink/src",
            "crates/ados-tailscale/src",
        ],
        &[
            // Programs and the web assets it serves.
            "/opt/ados/bin",
            "/opt/ados/share",
            "/opt/homebrew/bin",
            "/usr/bin",
            "/usr/local/bin",
            // The clock's sync marker.
            "/run/systemd/timesync/synchronized",
        ],
    ),
    unit(
        "ados-crsf",
        "ados-crsf",
        &["crates/ados-crsf/src"],
        &["/etc/ados/pairing.json", "/etc/ados/profile.conf"],
    ),
    unit("ados-gnss", "ados-gnss", &["crates/ados-gnss/src"], &[]),
    unit("ados-gpio", "ados-gpio", &["crates/ados-gpio/src"], &[]),
    unit(
        "ados-logd",
        "ados-logd",
        &["crates/ados-logd/src"],
        &["/etc/ados/pairing.json"],
    ),
    unit(
        "ados-lora",
        "ados-lora",
        &["crates/ados-lora-service/src"],
        &[],
    ),
    unit(
        "ados-mavlink",
        "ados-mavlink-router",
        &["crates/ados-mavlink-router/src"],
        &[],
    ),
    unit("ados-mediamtx-gs", "ados-groundlink", GROUNDLINK, &[]),
    unit("ados-mesh-pairing", "ados-groundlink", GROUNDLINK, &[]),
    unit("ados-pilot", "ados-pilot", &["crates/ados-pilot/src"], &[]),
    unit(
        "ados-plugin-host",
        "ados-plugin-host",
        &["crates/ados-plugin-host/src"],
        &[
            // Paths it writes into the plugins' own sandboxes.
            "/boot",
            "/lib",
            "/media",
            "/mnt",
            "/srv",
            "/usr/lib",
            "/usr/lib64",
            // A program and a login shell it names.
            "/opt/ados/venv/bin/ados-plugin-runner",
            "/usr/sbin/nologin",
        ],
    ),
    unit(
        "ados-radio-bind@",
        "",
        &["crates/ados-radio/src"],
        // The bind session's inputs, prepared by the supervisor, and the
        // radio service's own files.
        &[
            "/etc/ados/profile.conf",
            "/etc/ados/wfb",
            "/etc/bind.key",
            "/etc/bind.yaml",
            "/etc/drone.key",
        ],
    ),
    // Built outside this repository; it writes only its runtime directory.
    unit("ados-radiod", "ados-radiod", &[], &[]),
    unit(
        "ados-sensorhub",
        "ados-sensorhub",
        &["crates/ados-sensorhub-service/src"],
        &[],
    ),
    unit(
        "ados-supervisor",
        "ados-supervisor",
        &[
            "crates/ados-supervisor/src",
            "crates/ados-macpin/src",
            "crates/ados-tailscale/src",
            "crates/ados-hal-probe/src",
        ],
        &[
            // Programs.
            "/opt/homebrew/bin",
            "/usr/bin",
            "/usr/local/bin",
            // The regulatory database, the network identity and the machine id.
            "/lib/firmware/regulatory.db",
            "/usr/lib/firmware/regulatory.db",
            "/run/systemd/netif",
            "/run/udev",
            "/var/lib/dbus/machine-id",
            // Measured for free space and for what an upgrade left behind.
            "/opt/ados",
            "/var",
        ],
    ),
    unit(
        "ados-swarmbus",
        "ados-swarmbus",
        &["crates/ados-swarmbus/src"],
        &[],
    ),
    unit(
        "ados-tunnel-config",
        "ados-config-tunnel",
        &["crates/ados-config-tunnel/src"],
        &["/etc/ados/profile.conf"],
    ),
    unit(
        "ados-uplink-router",
        "ados-net",
        &["crates/ados-net/src"],
        &[],
    ),
    unit("ados-video", "ados-video", &["crates/ados-video/src"], &[]),
    unit(
        "ados-vision",
        "ados-vision",
        &["crates/ados-vision-engine/src"],
        &["/opt/ados/models/vision"],
    ),
    unit("ados-vision-hailo", "", NPU_SIDECAR, &[]),
    unit("ados-vision-rknn", "", NPU_SIDECAR, &[]),
    unit(
        "ados-wfb",
        "ados-radio",
        &["crates/ados-radio/src"],
        // The bind session's files (`ados-radio-bind@`) and the key at its
        // legacy place, read.
        &["/etc/bind.key", "/etc/bind.yaml", "/etc/drone.key"],
    ),
    unit("ados-wfb-receiver", "ados-groundlink", GROUNDLINK, &[]),
    unit("ados-wfb-relay", "ados-groundlink", GROUNDLINK, &[]),
    unit("ados-wfb-rx", "ados-groundlink", GROUNDLINK, &[]),
];

/// The top-level directories a path literal can start with.
const ROOTS: [&str; 13] = [
    "boot", "etc", "home", "lib", "media", "mnt", "opt", "root", "run", "srv", "tmp", "usr", "var",
];

fn agent_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn unit_body(name: &str) -> String {
    read(&agent_root().join(format!("data/systemd/{name}.service")))
}

fn values<'a>(body: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    body.lines()
        .filter_map(move |l| l.trim().strip_prefix(key)?.strip_prefix('='))
        .flat_map(str::split_whitespace)
}

/// The directories a strict unit may write.
fn writable(body: &str) -> Vec<String> {
    // Strict leaves the API file systems alone.
    let mut out: Vec<String> = ["/dev", "/proc", "/sys"].map(String::from).to_vec();
    out.extend(values(body, "ReadWritePaths").map(|p| p.trim_start_matches('-').to_string()));
    out.extend(values(body, "RuntimeDirectory").map(|p| format!("/run/{p}")));
    if values(body, "PrivateTmp").any(|v| v == "yes") {
        out.push("/tmp".to_string());
    }
    out
}

fn inside(path: &str, dirs: &[String]) -> bool {
    dirs.iter().any(|d| Path::new(path).starts_with(d))
}

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for path in entries.map(|e| e.unwrap().path()) {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.contains("test") {
            continue;
        }
        if path.is_dir() {
            source_files(&path, out);
        } else if name.ends_with(".rs") || name.ends_with(".py") {
            out.push(path);
        }
    }
}

/// The absolute paths in the string literals of `text`, without comments and
/// the inline test module, each cut where a format argument starts.
fn path_literals(text: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut out = BTreeSet::new();
    for (i, line) in lines.iter().enumerate() {
        let next = lines.get(i + 1).copied().unwrap_or("");
        if *line == "#[cfg(test)]" && next.starts_with("mod ") && next.ends_with('{') {
            break;
        }
        if line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        for literal in line.split('"').skip(1).step_by(2) {
            let end = literal
                .find(|c: char| c.is_whitespace() || "{*:,;\\".contains(c))
                .unwrap_or(literal.len());
            let path = literal[..end].trim_end_matches('/');
            let root = path.strip_prefix('/').and_then(|p| p.split('/').next());
            if root.is_some_and(|r| ROOTS.contains(&r)) {
                out.insert(path.to_string());
            }
        }
    }
    out
}

/// Every path literal of the unit's code, with the file it stands in.
fn named_paths(unit: &Unit) -> BTreeMap<String, PathBuf> {
    let mut files = Vec::new();
    for dir in unit.sources {
        source_files(&agent_root().join(dir), &mut files);
    }
    let mut out = BTreeMap::new();
    for file in files {
        for path in path_literals(&read(&file)) {
            out.entry(path).or_insert_with(|| file.clone());
        }
    }
    out
}

#[test]
fn every_path_the_code_names_is_writable_in_its_unit_or_only_read() {
    let mut outside = Vec::new();
    for unit in UNITS {
        let dirs = writable(&unit_body(unit.name));
        let reads: Vec<String> = unit.reads.iter().map(|r| r.to_string()).collect();
        for (path, file) in named_paths(unit) {
            if !inside(&path, &dirs) && !inside(&path, &reads) {
                outside.push(format!("{}: {path} ({})", unit.name, file.display()));
            }
        }
    }
    assert!(
        outside.is_empty(),
        "grant these in ReadWritePaths=, or list them as only read:\n{}",
        outside.join("\n")
    );
}

/// A listed read the code no longer names, or that the unit can write, would
/// hide the next real one under it.
#[test]
fn the_read_only_lists_carry_nothing_stale() {
    for unit in UNITS {
        let dirs = writable(&unit_body(unit.name));
        let named = named_paths(unit);
        for read in unit.reads {
            assert!(!inside(read, &dirs), "{}: {read} is writable", unit.name);
            assert!(
                named.keys().any(|p| Path::new(p).starts_with(read)),
                "{}: {read} is named nowhere",
                unit.name
            );
        }
    }
}

#[test]
fn every_sandboxed_unit_is_covered() {
    let listed: BTreeSet<String> = UNITS.iter().map(|u| u.name.to_string()).collect();
    let strict: BTreeSet<String> = ados_protocol::units::UNITS
        .iter()
        .map(|u| u.name.trim_end_matches(".service"))
        .filter(|name| values(&unit_body(name), "ProtectSystem").any(|v| v == "strict"))
        .map(str::to_string)
        .collect();
    assert_eq!(listed, strict);
}

/// The sidecars and sockets named through the path registry rather than by a
/// literal.
#[test]
fn every_registered_sidecar_and_socket_is_writable_where_it_is_written() {
    let registered = SIDECARS
        .iter()
        .map(|s| (s.path, s.writer))
        .chain(SOCKETS.iter().map(|s| (s.path, s.owner)));
    let mut checked = 0;
    for (path, writers) in registered {
        for writer in writers.split(", ") {
            for unit in UNITS.iter().filter(|u| u.writer == writer) {
                let dirs = writable(&unit_body(unit.name));
                assert!(inside(path, &dirs), "{} cannot write {path}", unit.name);
                checked += 1;
            }
        }
    }
    assert!(checked > 50, "the writer names no longer match: {checked}");
}

/// A `Type=notify` unit whose program never reports ready is killed at its
/// start timeout, forever.
#[test]
fn every_notify_unit_runs_code_that_notifies() {
    for unit in UNITS.iter().filter(|u| !u.sources.is_empty()) {
        if !values(&unit_body(unit.name), "Type").any(|v| v == "notify") {
            continue;
        }
        let mut files = Vec::new();
        source_files(&agent_root().join(unit.sources[0]), &mut files);
        assert!(
            files.iter().any(|f| {
                let text = read(f);
                text.contains("notify::ready(") || text.contains("NotifyState::Ready")
            }),
            "{} is Type=notify and its program never notifies",
            unit.name
        );
    }
}
