//! Lookups over [`UNITS`]: by name, by tier and by profile, and the per-profile
//! unit lists a profile install or a runtime profile switch acts on. Every list
//! follows table order.
//!
//! Every list a caller acts on takes the [`HostKind`]: on a personal computer
//! the [`UnitSpec::appliance_only`] rows are dropped, because each of them takes
//! over something the machine's owner already owns (the console, the display,
//! the Wi-Fi station, the routing table, the USB port's mode or the mesh). The
//! exception is the [`UnitSpec::hotspot`] rows, which such a computer runs when
//! its install was asked for a hotspot: every list takes that answer as
//! `hotspot` (the `hotspot: true` of `host.conf`). On an appliance it changes
//! nothing.

use super::{HostKind, Install, UnitSpec, UNITS};

/// Whether `unit` belongs on `host`, which was (`hotspot`) or was not asked to
/// host the drones' hotspot.
pub fn on_host(unit: &UnitSpec, host: HostKind, hotspot: bool) -> bool {
    !(host.is_personal() && unit.appliance_only) || (unit.hotspot && hotspot)
}

/// The row for `name`, given as the unit file name (`ados-wfb.service`) or
/// its stem (`ados-wfb`).
pub fn find(name: &str) -> Option<&'static UnitSpec> {
    let stem = name.strip_suffix(".service").unwrap_or(name);
    UNITS.iter().find(|u| u.stem() == stem)
}

/// The rows the supervisor manages, in catalog order.
pub fn supervised() -> impl Iterator<Item = &'static UnitSpec> {
    UNITS.iter().filter(|u| u.category.is_some())
}

/// Whether the ados-net uplink daemon (`ados-uplink-router`) runs on
/// `profile`, and so owns the Wi-Fi command socket. Accepts the underscore or
/// the hyphen spelling. Every other node serves that socket from the control
/// surface. On a personal computer the uplink daemon runs only to host the
/// hotspot; without one the control surface serves the socket there too.
pub fn net_daemon_owns_wifi(profile: &str, host: HostKind, hotspot: bool) -> bool {
    let profile = profile.replace('-', "_");
    match find("ados-uplink-router") {
        Some(u) => u.on_profile(&profile) && on_host(u, host, hotspot),
        None => false,
    }
}

/// The units installed on `profile`, in table order.
pub fn units_for_profile(
    profile: &str,
    host: HostKind,
    hotspot: bool,
) -> impl Iterator<Item = &'static UnitSpec> + '_ {
    UNITS
        .iter()
        .filter(move |u| u.on_profile(profile) && on_host(u, host, hotspot))
}

/// Units enable-linked whatever the profile: the supervisor, the plugin host
/// and the boot oneshots. A unit whose file has no `[Install]` section is
/// never in an enable list; the supervisor's start brings it up.
pub fn universal_units(host: HostKind, hotspot: bool) -> Vec<&'static str> {
    UNITS
        .iter()
        .filter(|u| u.install == Install::Universal && u.wanted_by.is_some())
        .filter(|u| on_host(u, host, hotspot))
        .map(|u| u.name)
        .collect()
}

/// The units enable-linked for `profile` (underscore form) on top of the
/// universal set.
pub fn profile_enable_units(profile: &str, host: HostKind, hotspot: bool) -> Vec<&'static str> {
    UNITS
        .iter()
        .filter(|u| u.install == Install::Profile && u.profiles.contains(&profile))
        .filter(|u| u.wanted_by.is_some())
        .filter(|u| on_host(u, host, hotspot))
        .map(|u| u.name)
        .collect()
}

/// The units a switch to `profile` stops and disables: a ground station drops
/// the air-side units, any other profile the ground-station units.
///
/// On a personal computer this also returns the profile's own appliance-only
/// units: they never run here, so a host that used to be an appliance has to
/// have them stopped and disabled rather than merely left out of the new lists.
///
/// A template row ([`UnitSpec::is_template`]) stands for its instances: stop
/// `name@*.service`, and there is nothing to disable.
pub fn other_profile_units(profile: &str, host: HostKind, hotspot: bool) -> Vec<&'static str> {
    UNITS
        .iter()
        .filter(|u| u.teardown && !u.on_profile(profile))
        .chain(
            UNITS
                .iter()
                .filter(move |u| u.profiles.contains(&profile) && !on_host(u, host, hotspot)),
        )
        .map(|u| u.name)
        .collect()
}

/// Every instance of a template unit, as a `systemctl stop` pattern
/// (`ados-hostapd@*.service`); `None` for a unit that runs under its own name.
pub fn instances(name: &str) -> Option<String> {
    let (stem, suffix) = name.split_once("@.")?;
    Some(format!("{stem}@*.{suffix}"))
}

/// The units kicked with `--no-block` once the supervisor is up on `profile`.
pub fn start_units(profile: &str, host: HostKind, hotspot: bool) -> Vec<&'static str> {
    UNITS
        .iter()
        .filter(|u| u.start_on_install && u.on_profile(profile) && on_host(u, host, hotspot))
        .map(|u| u.name)
        .collect()
}

/// The units an install's health gate requires enabled on `profile`.
pub fn health_units(profile: &str, host: HostKind, hotspot: bool) -> Vec<&'static str> {
    UNITS
        .iter()
        .filter(|u| u.health_check && u.on_profile(profile) && on_host(u, host, hotspot))
        .map(|u| u.name)
        .collect()
}

/// The appliance-only units an install of `profile` must stop and disable
/// because the host is personal (the hotspot's own only without a hotspot).
/// Empty on an appliance, and empty for a profile that ships none of them.
pub fn appliance_teardown_units(profile: &str, host: HostKind, hotspot: bool) -> Vec<&'static str> {
    if !host.is_personal() {
        return Vec::new();
    }
    UNITS
        .iter()
        .filter(|u| u.profiles.contains(&profile) && !on_host(u, host, hotspot))
        .map(|u| u.name)
        .collect()
}
