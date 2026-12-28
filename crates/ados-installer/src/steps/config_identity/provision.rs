//! The side-effecting provisioning steps: device id, config files, hostname and overlays.

use std::path::Path;

use ados_config::store::update_config_text;
use ados_protocol::fleet_join::rewrite_hosts_body;
use ados_protocol::identity::{default_node_name, mint_device_id};
use ados_term::exec;

use crate::ctx::Ctx;
use crate::env::DEVICE_ID_FILE;

use super::render::{
    cutover_note_body, default_config_yaml, default_display_arg, profile_conf_body,
    slugify_hostname, CUTOVER_NOTE_PATH,
};
use super::set_mode;

/// Mint or read the stable 12-hex device id. Never overwrites an existing id
/// (the running agent's identity is derived from it).
pub(super) fn ensure_device_id() -> anyhow::Result<String> {
    let path = Path::new(DEVICE_ID_FILE);
    if let Ok(existing) = std::fs::read_to_string(path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            tracing::info!(device_id = %trimmed, "device identity exists");
            return Ok(trimmed.to_string());
        }
    }
    let id = mint_device_id()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    ados_protocol::sidecar::write_atomic(path, format!("{id}\n").as_bytes(), 0o644)?;
    tracing::info!(device_id = %id, "device identity generated");
    Ok(id)
}

/// Auto-detect the FC serial port. Mirrors the bash glob order
/// (`/dev/ttyACM* /dev/ttyAMA* /dev/ttyUSB*`), returning the first node found
/// or an empty string. The agent re-detects at runtime; this is only the seed.
fn detect_fc_port() -> String {
    for prefix in ["/dev/ttyACM", "/dev/ttyAMA", "/dev/ttyUSB"] {
        let dir = Path::new("/dev");
        if let Ok(read) = std::fs::read_dir(dir) {
            let base = prefix.trim_start_matches("/dev/");
            let mut matches: Vec<String> = read
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.starts_with(base) && n.len() > base.len())
                .collect();
            matches.sort();
            if let Some(first) = matches.first() {
                return format!("/dev/{first}");
            }
        }
    }
    String::new()
}

/// Write the default config (skip-if-exists, matching `generate_default_config`).
/// A pre-existing config is left intact (an operator may have edited it / an
/// `--upgrade` preserves it); we only mint a fresh one on a clean box. A short
/// `agent.device_id` an older install left there is harmless: every reader
/// resolves the identity file first.
///
/// `region` (an ISO country code, or `None` for the unrestricted default) comes
/// from `--country` or the operator's onboarding choice.
pub(super) fn write_default_config(
    path: &Path,
    device_id: &str,
    name: Option<&str>,
    profile: &str,
    region: Option<&str>,
) -> std::io::Result<()> {
    if path.exists() {
        tracing::info!(
            path = %path.display(),
            "config already exists; leaving it intact"
        );
        return Ok(());
    }
    let agent_name = name
        .map(|n| n.to_string())
        .unwrap_or_else(|| default_node_name(device_id));
    let fc_port = detect_fc_port();
    if !fc_port.is_empty() {
        tracing::info!(fc_port = %fc_port, "detected flight controller serial port");
    }
    // Stamp the region acknowledgement only when a region is actually pinned.
    let ack_at = if region.is_some() {
        crate::result::now_iso8601_utc()
    } else {
        String::new()
    };
    let body = default_config_yaml(device_id, &agent_name, profile, &fc_port, region, &ack_at);
    let wrote = update_config_text(path, |current| Ok(current.is_none().then_some(body)))
        .map_err(std::io::Error::other)?;
    if wrote {
        tracing::info!("default config written");
    }
    Ok(())
}

/// Persist the resolved profile to `/etc/ados/profile.conf` so it survives
/// reboots and a later `--upgrade`. Idempotent overwrite of the one-line file.
pub(super) fn write_profile_conf(
    path: &Path,
    profile: &str,
    channel: &str,
    version: Option<&str>,
) -> std::io::Result<()> {
    let body = profile_conf_body(profile, channel, version);
    ados_protocol::sidecar::write_atomic(path, body.as_bytes(), 0o644)
}

/// Persist the resolved host kind, and whether this node runs the fleet hotspot,
/// to `/etc/ados/host.conf`, beside `profile.conf` and with the same fsync'd
/// write. Every later read of the host — the supervisor's catalog, the control
/// surface's bind scope, an `--upgrade` with no flags — comes from this file, so
/// it is written before any unit is deployed. Without it a workstation would
/// come up as an appliance.
pub(super) fn write_host_conf(
    path: &Path,
    host: ados_protocol::host_kind::HostKind,
    hotspot: bool,
) -> std::io::Result<()> {
    let body = ados_protocol::host_kind::conf_body(host, hotspot);
    ados_protocol::sidecar::write_atomic(path, body.as_bytes(), 0o644)?;
    tracing::info!(host = %host, hotspot, "host kind recorded");
    Ok(())
}

/// Set the system hostname from `--name` (slugified), rewrite the `/etc/hosts`
/// `127.0.1.1` line, and restart avahi so `<slug>.local` resolves. Best-effort
/// — a hostname failure must not abort the install.
pub(super) fn set_hostname(name: &str) {
    let slug = slugify_hostname(name);
    if slug.is_empty() {
        tracing::warn!(
            name,
            "--name slugified to empty; leaving hostname unchanged"
        );
        return;
    }
    // Idempotent: if the box is already this hostname, do nothing. A wizard
    // "Keep the current name" choice re-passes the existing hostname, and it
    // must not churn hostnamectl or restart avahi for a no-op rename.
    if crate::env::read_hostname() == slug {
        tracing::info!(slug = %slug, "hostname already set; leaving it unchanged");
        return;
    }
    // hostnamectl is the canonical setter; fall back to /etc/hostname.
    if !exec::run_ok("hostnamectl", &["set-hostname", &slug]) {
        tracing::warn!(slug = %slug, "hostnamectl failed; writing /etc/hostname directly");
        let _ = ados_protocol::sidecar::write_atomic(
            Path::new("/etc/hostname"),
            format!("{slug}\n").as_bytes(),
            0o644,
        );
    } else {
        tracing::info!(slug = %slug, "hostname set");
    }
    rewrite_hosts_127_0_1_1(&slug);
    // Reconcile mDNS so <slug>.local resolves (best-effort).
    let _ = exec::run("systemctl", &["restart", "avahi-daemon"]);
}

/// Keep the `/etc/hosts` `127.0.1.1` line pointing at the new hostname so name
/// resolution does not stall. Rewrites that one line, or appends it.
fn rewrite_hosts_127_0_1_1(slug: &str) {
    let path = Path::new("/etc/hosts");
    let current = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return,
    };
    let new = rewrite_hosts_body(&current, slug);
    if new != current {
        let _ = std::fs::write(path, new);
    }
}

/// Delegate the display + camera overlay provisioning to the brick-safe driver
/// scripts under the resolved source dir. Best-effort: a missing script or a
/// non-zero exit only degrades (the bash treats both as non-fatal).
///
/// Display default is profile-aware (the bash inverts the two): a ground
/// station auto-detects its panel; a drone defaults to `none`. Camera is the
/// inverse — a drone defaults to `auto`, a ground station to `none` — but the
/// camera auto-enable is still operator-gated, so without an explicit
/// `--camera` we pass `none` to match the bash safety gate.
pub(super) fn provision_overlays(ctx: &Ctx, source: Option<&Path>) {
    let source = match source {
        Some(s) => s,
        None => {
            tracing::warn!("no source dir resolved; skipping overlay provisioning");
            return;
        }
    };

    // ── Display ──
    let display_script = source.join("scripts/drivers/install-display-overlay.sh");
    if display_script.is_file() {
        let display_arg = ctx
            .args
            .display
            .clone()
            .unwrap_or_else(|| default_display_arg(&ctx.profile).to_string());
        let script_s = display_script.to_string_lossy();
        tracing::info!(display = %display_arg, "running display overlay installer");
        if !exec::run_ok(&script_s, &["--display", &display_arg]) {
            tracing::warn!("display overlay install returned non-zero (best-effort)");
        }
    } else {
        tracing::warn!("display overlay installer not found; skipping display provisioning");
    }

    // ── Camera ── operator-gated auto-enable: only auto when --camera given.
    let camera_script = source.join("scripts/drivers/install-camera-overlay.sh");
    if camera_script.is_file() {
        let camera_arg = ctx
            .args
            .camera
            .clone()
            .unwrap_or_else(|| "none".to_string());
        let script_s = camera_script.to_string_lossy();
        tracing::info!(camera = %camera_arg, "running camera overlay installer");
        if !exec::run_ok(&script_s, &["--camera", &camera_arg]) {
            tracing::warn!("camera overlay install returned non-zero (best-effort)");
        }
    } else {
        tracing::warn!("camera overlay installer not found; skipping camera provisioning");
    }
}

/// Deploy the operator CUTOVER note at `/etc/ados/CUTOVER`. Idempotent overwrite
/// — the text is stable across reinstalls. Best-effort: a write failure only
/// loses the note, it never aborts the install.
pub(super) fn write_cutover_note() {
    let path = Path::new(CUTOVER_NOTE_PATH);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(path, cutover_note_body()) {
        tracing::warn!(error = %e, "writing CUTOVER note failed");
        return;
    }
    set_mode(path, 0o644);
    tracing::info!("radio cutover note written");
}
