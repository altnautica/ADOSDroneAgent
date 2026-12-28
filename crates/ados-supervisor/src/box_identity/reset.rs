//! Turning a copied card into a box of its own.

use std::io;
use std::path::{Path, PathBuf};

use ados_config::store::update_config;
use ados_protocol::fleet_join::default_hostname;
use ados_protocol::identity::{default_node_name, mint_device_id};
use serde_norway::{Mapping, Value};

use super::Machine;

/// The one file of the mesh folder that is a setting, not an identity.
const MESH_ROLE: &str = "role";

/// Where the identity and everything issued to it live.
#[derive(Debug, Clone)]
pub struct BoxFiles {
    pub(super) device_id: PathBuf,
    /// The hardware the device id was issued on.
    pub(super) hardware: PathBuf,
    /// The environment file that repeats the device id to every service.
    pub(super) env: PathBuf,
    pub(super) config: PathBuf,
    /// `/etc/ados`.
    pub(super) etc: PathBuf,
    /// `/etc`.
    pub(super) system_etc: PathBuf,
    /// `/var/lib/ados`.
    pub(super) var_lib: PathBuf,
    pub(super) wfb_keys: PathBuf,
}

impl BoxFiles {
    pub(super) fn live() -> Self {
        let device_id = ados_protocol::identity::device_id_path();
        let etc = PathBuf::from("/etc/ados");
        Self {
            hardware: super::hardware_file(&device_id),
            device_id,
            env: etc.join("env"),
            config: ados_protocol::paths::config_path(),
            etc,
            system_etc: PathBuf::from("/etc"),
            var_lib: PathBuf::from("/var/lib/ados"),
            wfb_keys: ados_link_model::keys::wfb_key_dir(),
        }
    }

    /// The files that were issued to the old box or let somebody into it.
    pub(super) fn issued(&self) -> Vec<PathBuf> {
        let etc = |name: &str| self.etc.join(name);
        let var = |name: &str| self.var_lib.join(name);
        vec![
            // Who may call this node: the pairing key, the PIN, the tool tokens.
            etc("pairing.json"),
            etc("dashboard-pin.json"),
            etc("mcp-token.json"),
            // The fleet it joined over a hotspot.
            etc("fleet-membership.json"),
            etc("fleet-join.key"),
            // The hotspot passphrase made up for the old box.
            etc("ap-passphrase"),
            // The passphrase of the router the old box was wired to.
            etc("fleet-router-passphrase"),
            // The key its flight controller was enrolled with.
            etc("mavlink-signing.key"),
            // The radio key both ends of a bind hold.
            self.system_etc.join("drone.key"),
            self.system_etc.join("gs.key"),
            // The record that the old radio key once carried a link.
            var("wfb-pair-proof.json"),
            // A ground station's drones with their keys, and its live invite.
            var("fleet.json"),
            var("fleet-invite.json"),
            // The old fleet's stop order and message counters.
            var("swarmbus-orders.json"),
            var("swarmbus-replay.json"),
        ]
    }

    /// The folders that hold nothing else.
    pub(super) fn issued_dirs(&self) -> Vec<PathBuf> {
        vec![
            // The relay secret, the setup token, the extension token secret and
            // the tunnel token.
            self.etc.join("secrets"),
            // The radio keys, their session counters and the approved phones.
            self.wfb_keys.clone(),
            self.etc.join("certs"),
            // Rendered with the old passphrase and radio addresses.
            self.etc.join("hostapd"),
        ]
    }
}

/// Give the box a device id of its own and drop everything issued to `old`.
/// Returns the new id. Safe to run again after it was cut short.
///
/// A file that cannot be removed is named and does not stop the rest. Without a
/// new device id there is no new box, so that is the one failure returned.
pub(super) async fn reset(
    files: &BoxFiles,
    old: &str,
    machine: &dyn Machine,
) -> io::Result<String> {
    let new = mint_device_id()?;
    let mut kept = Vec::new();
    for path in files.issued() {
        note(&mut kept, &path, std::fs::remove_file(&path));
    }
    for dir in files.issued_dirs() {
        note(&mut kept, &dir, std::fs::remove_dir_all(&dir));
    }
    let mesh = files.etc.join("mesh");
    for entry in std::fs::read_dir(&mesh).into_iter().flatten().flatten() {
        if entry.file_name() != MESH_ROLE {
            note(&mut kept, &entry.path(), std::fs::remove_file(entry.path()));
        }
    }

    let edited = update_config(&files.config, |root| Ok(disown(root, old, &new)));
    let tunnel = match edited {
        Ok(write) => write.value,
        Err(e) => {
            kept.push(format!("{}: {e}", files.config.display()));
            None
        }
    };
    if let Some(unit) = tunnel {
        machine.stop_tunnel(&unit).await;
    }
    machine.forget_assigned_radio().await;
    // The default name carries the old id; one somebody chose does not.
    if default_hostname(old).is_some_and(|name| name == machine.hostname().trim()) {
        if let Some(name) = default_hostname(&new) {
            machine.set_hostname(&name).await;
        }
    }

    if let Ok(env) = std::fs::read_to_string(&files.env) {
        let body = env_with_id(&env, &new);
        note(
            &mut kept,
            &files.env,
            ados_protocol::sidecar::write_atomic(&files.env, body.as_bytes(), 0o600),
        );
    }
    ados_protocol::sidecar::write_atomic(&files.device_id, format!("{new}\n").as_bytes(), 0o644)?;

    tracing::warn!(
        old_device_id = old,
        new_device_id = %new,
        "box_identity_reset: this card was set up on another board, so it was copied or moved. \
         This node is a new one now and joins a fleet only with a valid join file"
    );
    if !kept.is_empty() {
        tracing::error!(not_cleared = ?kept, "box_identity_reset_incomplete");
    }
    Ok(new)
}

/// Remember `path` when `outcome` failed for another reason than its absence.
fn note(kept: &mut Vec<String>, path: &Path, outcome: io::Result<()>) {
    match outcome {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            kept.push(format!("{}: {e}", path.display()));
        }
        _ => {}
    }
}

/// `env` with its device id line naming `id`.
fn env_with_id(env: &str, id: &str) -> String {
    let key = ados_protocol::identity::ENV_DEVICE_ID;
    env.lines()
        .map(|line| {
            let own = line.split_once('=').is_some_and(|(name, _)| name == key);
            if own {
                format!("{key}={id}\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect()
}

/// Take the old box's identity out of the config and leave the settings. A
/// removed key reads as its default, as on a fresh install. Returns the tunnel
/// unit to stop when a tunnel was on: its token led to the old box, and two
/// boxes on one tunnel share its visitors at random.
fn disown(root: &mut Mapping, old: &str, new: &str) -> Option<String> {
    if let Some(agent) = section(root, &["agent"]) {
        if agent.contains_key("device_id") {
            agent.insert("device_id".into(), new.into());
        }
        if agent.get("name").and_then(Value::as_str) == Some(&default_node_name(old)) {
            agent.insert("name".into(), default_node_name(new).into());
        }
    }
    if let Some(wfb) = section(root, &["video", "wfb"]) {
        // A pairing switched this off. Without one the radio may pair again.
        if wfb.contains_key("paired_at") {
            wfb.remove("auto_pair_enabled");
        }
        for key in [
            "paired_at",
            "paired_with_device_id",
            "fleet_id",
            "fleet_slot",
        ] {
            wfb.remove(key);
        }
    }
    if let Some(ground) = section(root, &["ground_station"]) {
        ground.remove("paired_drone_id");
        ground.remove("paired_at");
    }
    let tunnel = section(root, &["remote_access", "cloudflare"])?;
    if tunnel.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    tunnel.insert("enabled".into(), false.into());
    let unit = tunnel
        .get("service_name")
        .and_then(Value::as_str)
        .unwrap_or("cloudflared")
        .trim();
    ados_config::side_effects::tunnel_unit_allowed(unit).then(|| unit.to_string())
}

/// The mapping at `path`, when the config has one.
fn section<'a>(root: &'a mut Mapping, path: &[&str]) -> Option<&'a mut Mapping> {
    path.iter()
        .try_fold(root, |map, key| map.get_mut(*key)?.as_mapping_mut())
}
