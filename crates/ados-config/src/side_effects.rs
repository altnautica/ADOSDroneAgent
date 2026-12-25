//! What a config write must do beyond the file itself.
//!
//! Five lanes mirror a config change onto the node, and every config writer
//! (the native `PUT /api/config`, and the Python writer through
//! `ados-control --apply-config-side-effects`) runs them through [`apply`]:
//!
//! * **CRSF** (`radio.crsf`): the `crsf-enabled` marker the `ados-crsf` unit
//!   gates on mirrors `enabled`. A slice change kicks an enabled lane with
//!   `reload-or-restart` and stops a disabled one; a change to the router's
//!   view of the slice (the pinned device, the RC module ports, the
//!   MAVLink-over-ELRS source, the
//!   command direction) `try-restart`s `ados-mavlink`, which loads that view
//!   once at startup.
//! * **Config tunnel** (`radio.tunnel`): the `tunnel-enabled` marker mirrors
//!   `enabled`; a slice change kicks `ados-tunnel-config` with
//!   `reload-or-restart`.
//! * **LoRa** (`lora`): the `lora-enabled` marker mirrors `enabled`; a slice
//!   change, or a `network.regulatory` change while enabled (the region
//!   fallback), kicks `ados-lora` with `reload-or-restart` (stop when off).
//! * **Setup AP** (`network.hotspot`): the `hotspot-enabled` marker mirrors
//!   `enabled`; a slice change `try-restart`s `ados-hostapd` and either
//!   `reload-or-restart`s `ados-dnsmasq-gs` (enabled) or clears its latched
//!   failure and stops it (disabled).
//! * **Sensor hub** (`sensors.hub`): the `sensorhub-enabled` marker mirrors an
//!   explicit `transport` (`serial:...` / `tcp:...`; absent for `auto`, where
//!   the hub's USB presence marker gates the unit instead). A slice change
//!   kicks `ados-sensorhub` with `reload-or-restart`: in `auto` the service
//!   still runs when a hub is attached, so a change never means stop.
//! * **Remote access** (`remote_access`): when the tunnel posture or the unit
//!   name changes, `enable --now` or `disable --now` the tunnel unit (a renamed
//!   unit stops the old one first). Only names starting with `cloudflared` are
//!   acted on, so a config value cannot stop an arbitrary unit.
//!
//! Markers are reconciled on every write (idempotent, self-healing); units are
//! kicked only when their own slice changed. Everything is best-effort: a marker
//! or systemctl failure is recorded in the report and never fails a write that
//! already landed.
//!
//! [`links_dropped`] runs the same lanes without touching anything, so the
//! armed interlock judges a write by what it would do.

use std::path::Path;

use ados_protocol::units::UNITS;
use serde::Serialize;
use serde_json::Value;

/// The outcome of one side-effect pass.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct SideEffectReport {
    /// Markers created or removed, by file name.
    pub markers_changed: Vec<String>,
    /// Every command issued, as one space-joined line each.
    pub commands: Vec<String>,
    /// Marker IO errors, refused unit names and commands that failed.
    pub failures: Vec<String>,
}

/// Bring markers and units in line with a write from `old` to `new` (raw
/// config documents; a non-mapping reads as empty). Markers live in `etc_dir`.
/// `run` issues each unit command and reports whether it succeeded; the caller
/// owns how a command is bounded (the route runs them as timed async probes).
pub fn apply(
    old: &Value,
    new: &Value,
    etc_dir: &Path,
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> SideEffectReport {
    apply_on(launchd_uid(), old, new, etc_dir, run)
}

/// The link-carrying units (`drops_link` in the unit table) that [`apply`]
/// would start, stop or restart for this write. Nothing is written or run.
pub fn links_dropped(old: &Value, new: &Value, etc_dir: &Path) -> Vec<&'static str> {
    links_dropped_on(launchd_uid(), old, new, etc_dir)
}

/// [`links_dropped`] for an explicit service manager.
fn links_dropped_on(
    launchd: Option<u32>,
    old: &Value,
    new: &Value,
    etc_dir: &Path,
) -> Vec<&'static str> {
    let units = std::cell::RefCell::new(Vec::new());
    let note = |_: &str, args: &[&str]| {
        if !best_effort(args) {
            let unit = args.last().and_then(|target| link_unit(launchd, target));
            units.borrow_mut().extend(unit);
        }
        true
    };
    run_lanes(launchd, old, new, etc_dir, &note, true);
    units.into_inner()
}

/// The link-carrying unit a command's `target` names, as systemd or launchd
/// spells it.
fn link_unit(launchd: Option<u32>, target: &str) -> Option<&'static str> {
    let job = |name: &str| {
        launchd.is_some_and(|uid| ados_protocol::launchd::service_target(uid, name) == target)
    };
    UNITS
        .iter()
        .filter(|unit| unit.drops_link)
        .map(|unit| unit.name)
        .find(|name| *name == target || job(name))
}

/// Whether a command only tidies up: systemd refuses `reset-failed` for a unit
/// it has not loaded, and nothing is left undone.
pub fn best_effort<S: AsRef<str>>(command: &[S]) -> bool {
    command.iter().any(|arg| arg.as_ref() == "reset-failed")
}

/// The user whose launchd domain holds the agent's jobs, `None` where the
/// service manager is systemd.
fn launchd_uid() -> Option<u32> {
    #[cfg(target_os = "macos")]
    return Some(ados_protocol::launchd::current_uid());
    #[cfg(not(target_os = "macos"))]
    None
}

/// [`apply`] for an explicit service manager.
fn apply_on(
    launchd: Option<u32>,
    old: &Value,
    new: &Value,
    etc_dir: &Path,
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> SideEffectReport {
    run_lanes(launchd, old, new, etc_dir, run, false)
}

/// Every lane once. `dry_run` leaves the markers alone; `run` still receives
/// each command.
fn run_lanes(
    launchd: Option<u32>,
    old: &Value,
    new: &Value,
    etc_dir: &Path,
    run: &dyn Fn(&str, &[&str]) -> bool,
    dry_run: bool,
) -> SideEffectReport {
    let mut fx = Effects {
        launchd,
        etc_dir,
        run,
        dry_run,
        report: SideEffectReport::default(),
    };
    fx.crsf(old, new);
    fx.tunnel(old, new);
    fx.lora(old, new);
    fx.hotspot(old, new);
    fx.host_share(old, new);
    fx.remote_access(old, new);
    fx.sensorhub(old, new);
    fx.report
}

struct Effects<'a> {
    /// The launchd user on a Mac, which has no `systemctl`.
    launchd: Option<u32>,
    etc_dir: &'a Path,
    run: &'a dyn Fn(&str, &[&str]) -> bool,
    /// Only say what would happen: no marker is written.
    dry_run: bool,
    report: SideEffectReport,
}

static EMPTY: Value = Value::Null;

/// The mapping at `path` of a raw document, or null when any level is absent
/// or not a mapping (compared as "empty").
fn slice<'v>(doc: &'v Value, path: &[&str]) -> &'v Value {
    let found = path
        .iter()
        .try_fold(doc, |node, key| node.as_object().and_then(|m| m.get(*key)));
    match found {
        Some(v) if v.is_object() => v,
        _ => &EMPTY,
    }
}

/// Python truthiness of a config value; absent is false.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn enabled(slice: &Value) -> bool {
    truthy(slice.get("enabled"))
}

/// Whether the host is shared on the local network. Absent reads as `false`:
/// a personal computer's ground station is reachable only from itself until the
/// operator says otherwise.
fn share_on_lan(host: &Value) -> bool {
    truthy(host.get("share_on_lan"))
}

/// The projection of `radio.crsf` the MAVLink router consumes: the pinned
/// device, the RC module ports (excluded from FC discovery like the pin), the
/// resolved MAVLink-over-ELRS source and the command direction.
fn router_view(crsf: &Value) -> (Value, Vec<Value>, Option<&'static str>, bool) {
    let device = crsf.get("device").cloned().unwrap_or(Value::Null);
    let module_ports: Vec<Value> = crsf
        .get("modules")
        .and_then(Value::as_array)
        .map(|modules| {
            modules
                .iter()
                .filter_map(|m| m.get("port").cloned())
                .collect()
        })
        .unwrap_or_default();
    if enabled(crsf) && crsf.get("mode").and_then(Value::as_str) == Some("mavlink") {
        let source = match crsf.get("mavlink_transport").and_then(Value::as_str) {
            Some("backpack_wifi") => "backpack_wifi",
            _ => "serial",
        };
        (
            device,
            module_ports,
            Some(source),
            truthy(crsf.get("mavlink_command_enabled")),
        )
    } else {
        (device, module_ports, None, false)
    }
}

/// `(tunnel wanted, unit name)`; an absent block is provider `none`, unit
/// `cloudflared`.
fn posture(doc: &Value) -> (bool, String) {
    let remote = slice(doc, &["remote_access"]);
    let cf = slice(remote, &["cloudflare"]);
    let unit = cf
        .get("service_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("cloudflared")
        .to_string();
    let wanted = remote.get("provider").and_then(Value::as_str) == Some("cloudflare")
        && cf.get("enabled") == Some(&Value::Bool(true));
    (wanted, unit)
}

/// A tunnel unit name this module may act on.
pub fn tunnel_unit_allowed(unit: &str) -> bool {
    unit.strip_prefix("cloudflared").is_some_and(|rest| {
        rest.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._-".contains(c))
    })
}

/// True when a `sensors.hub.transport` value names an explicit transport
/// (`serial:<device>` or `tcp:<host>:<port>`) rather than `auto`.
pub fn sensorhub_transport_explicit(transport: &str) -> bool {
    let t = transport.trim();
    t.strip_prefix("serial:")
        .or_else(|| t.strip_prefix("tcp:"))
        .is_some_and(|rest| !rest.trim().is_empty())
}

impl Effects<'_> {
    fn systemctl(&mut self, args: &[&str]) {
        self.command("systemctl", args);
    }

    fn command(&mut self, program: &str, args: &[&str]) {
        let line = format!("{program} {}", args.join(" "));
        if !(self.run)(program, args) && !best_effort(args) {
            tracing::debug!(command = %line, "config side-effect command failed");
            self.report.failures.push(line.clone());
        }
        self.report.commands.push(line);
    }

    /// Mirror `wanted` onto the marker; true when its presence changed.
    fn marker(&mut self, name: &str, wanted: bool) -> bool {
        let path = self.etc_dir.join(name);
        let exists = path.exists();
        if self.dry_run {
            return wanted != exists;
        }
        let result = match (wanted, exists) {
            (true, false) => std::fs::write(&path, b""),
            (false, true) => std::fs::remove_file(&path),
            _ => return false,
        };
        match result {
            Ok(()) => {
                tracing::info!(marker = name, present = wanted, "config marker reconciled");
                self.report.markers_changed.push(name.to_string());
                true
            }
            Err(e) => {
                tracing::warn!(marker = name, error = %e, "config marker reconcile failed");
                self.report.failures.push(format!("{name}: {e}"));
                false
            }
        }
    }

    fn crsf(&mut self, old: &Value, new: &Value) {
        let (before, after) = (
            slice(old, &["radio", "crsf"]),
            slice(new, &["radio", "crsf"]),
        );
        let flipped = self.marker("crsf-enabled", enabled(after));
        if flipped || before != after {
            // A running unit is never re-checked against its marker condition,
            // and the unit's ExecReload is a SIGHUP, so `reload-or-restart`
            // would leave a disabled lane resident. Off means stop.
            let verb = if enabled(after) {
                "reload-or-restart"
            } else {
                "stop"
            };
            self.systemctl(&["--no-block", verb, "ados-crsf.service"]);
        }
        if router_view(before) != router_view(after) {
            self.systemctl(&["--no-block", "try-restart", "ados-mavlink.service"]);
        }
    }

    fn tunnel(&mut self, old: &Value, new: &Value) {
        let (before, after) = (
            slice(old, &["radio", "tunnel"]),
            slice(new, &["radio", "tunnel"]),
        );
        let flipped = self.marker("tunnel-enabled", enabled(after));
        if flipped || before != after {
            self.systemctl(&[
                "--no-block",
                "reload-or-restart",
                "ados-tunnel-config.service",
            ]);
        }
    }

    /// The LoRa lane follows `lora` and, for its region fallback, the
    /// country setting `network.regulatory`.
    fn lora(&mut self, old: &Value, new: &Value) {
        let (before, after) = (slice(old, &["lora"]), slice(new, &["lora"]));
        let country_changed =
            slice(old, &["network", "regulatory"]) != slice(new, &["network", "regulatory"]);
        let flipped = self.marker("lora-enabled", enabled(after));
        if flipped || before != after || (country_changed && enabled(after)) {
            let verb = if enabled(after) {
                "reload-or-restart"
            } else {
                "stop"
            };
            self.systemctl(&["--no-block", verb, "ados-lora.service"]);
        }
    }

    fn hotspot(&mut self, old: &Value, new: &Value) {
        let (before, after) = (
            slice(old, &["network", "hotspot"]),
            slice(new, &["network", "hotspot"]),
        );
        let flipped = self.marker("hotspot-enabled", enabled(after));
        if !(flipped || before != after) {
            return;
        }
        self.systemctl(&["--no-block", "try-restart", "ados-hostapd.service"]);
        if enabled(after) {
            self.systemctl(&["--no-block", "reload-or-restart", "ados-dnsmasq-gs.service"]);
        } else {
            // systemd keeps a unit's last failure until it is reset, so an AP
            // turned off would otherwise still show a failed unit.
            self.systemctl(&["--no-block", "reset-failed", "ados-dnsmasq-gs.service"]);
            self.systemctl(&["--no-block", "stop", "ados-dnsmasq-gs.service"]);
        }
    }

    /// `host.share_on_lan`: whether phones and tablets on this network may reach
    /// a ground station running on somebody's own computer.
    ///
    /// The flag decides a bind scope, not a marker file, so a flip has to
    /// restart the two listeners that read it once at startup: the control front
    /// (which binds the wildcard or loopback) and the media server (which
    /// advertises a reachable WebRTC host or a loopback one). Both are
    /// `--no-block` restarts: the operator is watching the surface that issues
    /// the write, and a blocking restart there would hang their own request.
    ///
    /// On a Mac only the control front is a launchd job, and `kickstart -k`
    /// replaces the running instance.
    fn host_share(&mut self, old: &Value, new: &Value) {
        let (before, after) = (
            share_on_lan(slice(old, &["host"])),
            share_on_lan(slice(new, &["host"])),
        );
        if before == after {
            return;
        }
        if let Some(uid) = self.launchd {
            let front = ados_protocol::launchd::service_target(uid, "ados-control.service");
            self.command("launchctl", &["kickstart", "-k", &front]);
            return;
        }
        for unit in ["ados-control.service", "ados-mediamtx-gs.service"] {
            self.systemctl(&["--no-block", "try-restart", unit]);
        }
    }

    fn remote_access(&mut self, old: &Value, new: &Value) {
        let (before, after) = (posture(old), posture(new));
        if before == after {
            return;
        }
        let ((was_wanted, old_unit), (wanted, unit)) = (before, after);
        if was_wanted && old_unit != unit {
            self.kick_tunnel(&old_unit, false);
        }
        self.kick_tunnel(&unit, wanted);
    }

    fn kick_tunnel(&mut self, unit: &str, wanted: bool) {
        if !tunnel_unit_allowed(unit) {
            tracing::warn!(unit, "remote-access unit name refused");
            self.report
                .failures
                .push(format!("remote-access unit refused: {unit}"));
            return;
        }
        let verb = if wanted { "enable" } else { "disable" };
        self.systemctl(&["--no-block", verb, "--now", unit]);
    }

    fn sensorhub(&mut self, old: &Value, new: &Value) {
        let (before, after) = (
            slice(old, &["sensors", "hub"]),
            slice(new, &["sensors", "hub"]),
        );
        let explicit = after
            .get("transport")
            .and_then(Value::as_str)
            .is_some_and(sensorhub_transport_explicit);
        let flipped = self.marker("sensorhub-enabled", explicit);
        if flipped || before != after {
            self.systemctl(&["--no-block", "reload-or-restart", "ados-sensorhub.service"]);
        }
    }
}

#[cfg(test)]
mod tests;
