//! `GET` and `PUT /api/v1/ground-station/network/fleet-router`: the operator's
//! own Wi-Fi router, which the fleet's drones may join instead of, or beside, the
//! hotspot.
//!
//! The name, the wired port and the switch are saved to the agent config; the
//! passphrase goes to a file of its own that only root reads and no answer
//! carries. Nothing on this station has to be restarted for any of them: the
//! router runs itself, and whoever needs the settings reads them as it goes.
//!
//! A personal computer answers only itself until it is told otherwise, and no
//! drone could register with it. Switching the router on opens it to the network
//! in the same write.

use std::net::Ipv4Addr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ados_config::fleet_router::{fleet_router_settings_from, FleetRouterSettings};
use ados_control_core::probe::{offload, status_only, PROBE_TIMEOUT};
use ados_control_core::routes::error::coded;
use ados_net::fleet_router::{passphrase_at, wired_ports, Surroundings, WiredPort, NOT_SET_UP};
use ados_protocol::fleet_join::FLEET_ROUTER_PSK_FILE;

use super::ap::stranded;
use super::*;
use crate::routes::wire::Reply;

/// The `PUT .../network/fleet-router` body. What is absent stays as it is.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FleetRouterUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The router's Wi-Fi name, 1 to 32 bytes; an empty string means
    /// "unchanged".
    #[serde(default)]
    pub ssid: Option<String>,
    /// Write-only: no read returns it. An empty string means "unchanged".
    #[serde(default)]
    pub passphrase: Option<String>,
    /// The MAC address of the wired port the router is on; an empty string goes
    /// back to the only one that has an address.
    #[serde(default)]
    pub interface: Option<String>,
}

/// The router as this station sees it. Fields in sorted wire order.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct FleetRouterView {
    /// This station's address on the router, `null` while it has none or the
    /// router is switched off.
    pub addr: Option<Ipv4Addr>,
    pub enabled: bool,
    /// The wired port the router was found on.
    pub iface: Option<String>,
    /// The MAC address of the port the operator chose; empty for automatic.
    pub interface: String,
    /// Whether a passphrase is kept. The passphrase itself is never answered.
    pub passphrase_set: bool,
    /// Every wired port of this computer.
    pub ports: Vec<RouterPort>,
    /// Why drones cannot use the router, in words an operator can act on.
    /// `null` while it is switched off.
    pub problem: Option<String>,
    pub ssid: String,
    /// What the operator should do besides, such as reserving the address.
    pub warnings: Vec<String>,
}

/// One wired port of this computer.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RouterPort {
    /// Its first private address, `null` without one.
    pub addr: Option<Ipv4Addr>,
    pub mac: String,
    pub name: String,
}

/// What the two routes work on.
pub(super) struct Site {
    pub(super) config: PathBuf,
    pub(super) passphrase: PathBuf,
    /// Whether this is somebody's own computer.
    pub(super) personal: bool,
    pub(super) ports: Vec<WiredPort>,
    /// The drones that joined over the router.
    pub(super) drones: usize,
    /// This station's address as the live join file names it.
    pub(super) invited: Option<Ipv4Addr>,
}

impl Site {
    fn live(config: PathBuf) -> Self {
        let slots = crate::routes::gs_fleet_slot::registered_slots();
        Self {
            config,
            passphrase: PathBuf::from(FLEET_ROUTER_PSK_FILE),
            personal: ados_protocol::host_kind::read_host_kind().is_personal(),
            ports: wired_ports(),
            drones: slots.iter().filter(|s| s.via_router()).count(),
            invited: crate::routes::gs_fleet_join::invited_router_addr(),
        }
    }

    /// Whether this computer answers others on the network. Read from the file: a
    /// save has to see what it just wrote.
    fn shared(&self) -> bool {
        !self.personal || ados_config::shared_on_lan(&self.config)
    }

    fn view(&self) -> Result<FleetRouterView, String> {
        let settings = fleet_router_settings_from(&self.config)?;
        let passphrase_set = passphrase_at(&self.passphrase).is_some();
        let around = Surroundings {
            passphrase: passphrase_set,
            shared: self.shared(),
            ports: &self.ports,
        };
        let (found, problem) = match settings.enabled.then(|| around.station(&settings)) {
            None => (None, None),
            Some(Ok(found)) => (Some(found), None),
            Some(Err(why)) => (None, Some(why)),
        };
        let addr = found.as_ref().map(|found| found.addr);
        Ok(FleetRouterView {
            warnings: addr
                .and_then(|now| moved(self.invited?, now))
                .into_iter()
                .collect(),
            addr,
            enabled: settings.enabled,
            iface: found.map(|found| found.iface),
            interface: settings.interface,
            passphrase_set,
            ports: self
                .ports
                .iter()
                .map(|port| RouterPort {
                    addr: port.addrs.first().map(|(addr, _)| *addr),
                    mac: port.mac.clone(),
                    name: port.name.clone(),
                })
                .collect(),
            problem,
            ssid: settings.ssid,
        })
    }
}

/// What a changed address asks of the operator.
pub(super) fn moved(old: Ipv4Addr, new: Ipv4Addr) -> Option<String> {
    (old != new).then(|| {
        format!(
            "This computer's address on the router changed from {old} to {new}. Reserve {old} for it in the router."
        )
    })
}

fn refused(why: String) -> Response {
    coded(StatusCode::BAD_REQUEST, "E_ROUTER_INVALID_CONFIG", why)
}

fn failed(why: String) -> Response {
    tracing::error!(error = %why, "fleet_router_not_saved");
    coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        "E_ROUTER_SAVE_FAILED",
        format!("The router's settings could not be saved: {why}"),
    )
}

/// `GET .../network/fleet-router`.
pub async fn get_network_fleet_router(State(state): State<AppState>) -> Reply<FleetRouterView> {
    let config = state.paths.config.clone();
    let view = offload(move || Site::live(config).view()).await;
    view.unwrap_or_else(|| Err("they could not be read".into()))
        .map(Json)
        .map_err(|why| {
            coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_ROUTER_UNREADABLE",
                format!("The router's settings cannot be read: {why}"),
            )
        })
}

/// `PUT .../network/fleet-router`: the router as it is after the change.
///
/// Settings drones could not join with are a 400 `E_ROUTER_INVALID_CONFIG`; a
/// save that fails is a 500 `E_ROUTER_SAVE_FAILED` with nothing changed. A new
/// name or passphrase strands the drones that hold the old one, and the answer
/// warns of it.
pub async fn put_network_fleet_router(
    State(state): State<AppState>,
    Json(update): Json<FleetRouterUpdate>,
) -> Reply<FleetRouterView> {
    let config = state.paths.config.clone();
    let saved = offload(move || put_at(&Site::live(config), update)).await;
    let (view, commands) = saved.unwrap_or_else(|| Err(failed("it stopped half way".into())))?;
    if !commands.is_empty() {
        tokio::spawn(run_later(commands));
    }
    Ok(Json(view))
}

/// How long the unit commands wait, so the answer reaches the caller before a
/// restart of this very service.
const REPLY_GRACE: Duration = Duration::from_millis(200);

async fn run_later(commands: Vec<Vec<String>>) {
    tokio::time::sleep(REPLY_GRACE).await;
    for command in commands {
        let Some((program, args)) = command.split_first() else {
            continue;
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if !status_only(program, &args, PROBE_TIMEOUT).await {
            tracing::warn!(command = %command.join(" "), "fleet_router_side_effect_failed");
        }
    }
}

/// Held while the settings are saved.
static SAVING: Mutex<()> = Mutex::new(());

/// What an operator is told who switches the router off on a personal computer:
/// it may be open for other reasons, so it is not closed for them.
const STILL_SHARED: &str = "Other devices on the network can still reach this computer. If only the router needed that, turn off \"Share on the local network\".";

/// Save `update` at `site`: the router after it, and the unit commands the
/// change of the config asks for.
// The error arm is the finished error response; boxing it would only allocate.
#[allow(clippy::result_large_err)]
pub(super) fn put_at(
    site: &Site,
    mut update: FleetRouterUpdate,
) -> Result<(FleetRouterView, Vec<Vec<String>>), Response> {
    update.ssid = update.ssid.filter(|s| !s.is_empty());
    update.passphrase = update.passphrase.filter(|p| !p.is_empty());
    update.interface = update.interface.map(|mac| mac.trim().to_ascii_lowercase());
    ados_net::managers::validate_ap_settings(
        update.ssid.as_deref(),
        update.passphrase.as_deref(),
        None,
    )
    .map_err(refused)?;
    if let Some(mac) = update.interface.as_deref() {
        if !mac.is_empty() && !ados_net::managers::wifi_client::fleet::is_bssid(mac) {
            return Err(refused(
                "Name the wired port by its MAC address, or leave it empty.".into(),
            ));
        }
    }

    // The passphrase and the config are two files, saved as one.
    let _saving = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
    let before = fleet_router_settings_from(&site.config).map_err(failed)?;
    let old_passphrase = passphrase_at(&site.passphrase);
    let after = FleetRouterSettings {
        enabled: update.enabled.unwrap_or(before.enabled),
        ssid: update.ssid.unwrap_or_else(|| before.ssid.clone()),
        interface: update.interface.unwrap_or_else(|| before.interface.clone()),
    };
    let passphrase = update.passphrase.or_else(|| old_passphrase.clone());
    if after.enabled && (after.ssid.is_empty() || passphrase.is_none()) {
        return Err(refused(NOT_SET_UP.into()));
    }

    // The passphrase first: the config is what switches the router on.
    let rekeyed = passphrase != old_passphrase;
    if let Some(new) = passphrase.as_deref().filter(|_| rekeyed) {
        store_passphrase(&site.passphrase, new).map_err(|e| failed(e.to_string()))?;
    }
    let commands = persist(site, &after).map_err(|why| {
        if rekeyed {
            restore(&site.passphrase, old_passphrase.as_deref());
        }
        failed(why)
    })?;

    let mut view = site.view().map_err(failed)?;
    if rekeyed || after.ssid != before.ssid {
        view.warnings.extend(stranded(site.drones, "router"));
    }
    if before.enabled && !after.enabled && site.personal && site.shared() {
        view.warnings.push(STILL_SHARED.into());
    }
    Ok((view, commands))
}

fn store_passphrase(path: &Path, passphrase: &str) -> std::io::Result<()> {
    ados_protocol::sidecar::write_atomic(path, format!("{passphrase}\n").as_bytes(), 0o600)
}

/// Put the passphrase back that was kept before a save that failed.
fn restore(path: &Path, old: Option<&str>) {
    let restored = match old {
        Some(old) => store_passphrase(path, old),
        None => std::fs::remove_file(path),
    };
    if let Err(error) = restored {
        tracing::error!(%error, "fleet_router_passphrase_not_restored");
    }
}

/// Merge `router` into the config, preserving every other key. Answers the unit
/// commands the change issues, to run once the caller has its answer.
fn persist(site: &Site, router: &FleetRouterSettings) -> Result<Vec<Vec<String>>, String> {
    use serde_norway::Value as Yaml;
    let write = update_config(&site.config, |root| {
        let before = root.clone();
        let saved = section_path(root, &["network", "fleet_router"]);
        saved.insert("enabled".into(), router.enabled.into());
        saved.insert("ssid".into(), router.ssid.as_str().into());
        saved.insert("interface".into(), router.interface.as_str().into());
        if router.enabled && site.personal {
            section_path(root, &["host"]).insert("share_on_lan".into(), true.into());
        }
        Ok((before, root.clone()))
    })
    .map_err(|e| e.to_string())?;
    let (before, after) = write.value;
    let as_json = |m| serde_json::to_value(Yaml::Mapping(m));
    // The settings are saved by now; without the effects they apply at the next
    // start.
    let (Ok(before), Ok(after)) = (as_json(before), as_json(after)) else {
        tracing::warn!("fleet_router_side_effects_skipped: the config has a key that is not text");
        return Ok(Vec::new());
    };
    let issued = std::cell::RefCell::new(Vec::new());
    let run = |program: &str, args: &[&str]| {
        let words = std::iter::once(program).chain(args.iter().copied());
        issued
            .borrow_mut()
            .push(words.map(str::to_string).collect());
        true
    };
    let etc_dir = site.config.parent().unwrap_or(Path::new("."));
    let report = ados_config::side_effects::apply(&before, &after, etc_dir, &run);
    if !report.failures.is_empty() {
        tracing::warn!(failures = ?report.failures, "fleet_router_side_effects_partly_failed");
    }
    Ok(issued.into_inner())
}

#[cfg(test)]
#[path = "fleet_router_tests.rs"]
mod tests;
