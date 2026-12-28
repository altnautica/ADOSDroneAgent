//! `POST /api/v1/network/fleet-leave`: this drone's ground station removed it
//! from the fleet, and the drone drops what the station gave it.
//!
//! The station frees the drone's slot for another aircraft only on this answer,
//! so `left` is said once everything is off the disk: the fleet's radio key, the
//! slot and address on the radio, the relay secret, the membership with the key
//! it registered, and the pairing when it is that station's. A node its operator
//! paired before it joined keeps that pairing. Only the station that asks is
//! dropped: a drone that has since joined another one keeps everything of it,
//! and answers `left` because nothing of the asking one remains. In the same way
//! a radio on another station's key keeps that key, its address and the relay
//! secret when the station whose hotspot the drone joined removes it.
//!
//! A join that is still finishing holds the pairing's lock, so this waits for it
//! and drops what it wrote.
//!
//! The answer travels over a link that is about to go, so the radio is stopped
//! and the saved hotspot is forgotten a moment later. The station cannot ask
//! again after that: the keys that proved it are gone. When the answer is lost,
//! it keeps the slot reserved until an operator frees it.
//!
//! The host name and the Wi-Fi country stay: the name is the drone's own, and
//! the country is where it is, not whose it is.
//!
//! Like any change that can cost the drone its link, it is refused unless the
//! aircraft is known to be disarmed or has no flight controller at all. Every
//! refusal is `{"error": "<code>", "detail": "<why>"}`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_config::store::{section_path, update_config};
use ados_control_core::pairing_store::{self, PairingDoc};
use ados_control_core::probe::{capture_systemctl, offload};
use ados_control_core::state::{AppState, PairingPaths};
use ados_link_model::{fleet_key, keys};
use ados_net::managers::wifi_client::fleet::FleetNetwork;
use ados_net::TokioCmdRunner;
use ados_protocol::fleet_join::{
    FleetMembership, MEMBERSHIP_FILE, PENDING_FILE, REGISTERED_KEY_FILE,
};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_norway::Value as Yaml;

use super::network_fleet_ap::refuse;

/// How long the links stay up for the answer, which crosses the radio in several
/// pieces.
const ANSWER_GRACE: Duration = Duration::from_secs(5);
const RADIO_UNIT: &str = "ados-wfb.service";
const RESTART_TIMEOUT: Duration = Duration::from_secs(30);

/// The `POST /network/fleet-leave` body.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FleetLeaveRequest {
    /// The ground station that asks.
    pub gs_device_id: String,
    /// The public name of the radio key it runs its fleet on; `null` without
    /// one.
    pub radio_key: Option<String>,
}

/// `POST /network/fleet-leave`: nothing of the asking station's fleet is left.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FleetLeft {
    /// Always `true`.
    pub left: bool,
}

/// Where a drone keeps what a ground station gave it.
#[derive(Clone)]
struct Held {
    node: PairingPaths,
    /// The drone half of the fleet's key pair, which the radio's own copy and
    /// the presence beacons come from.
    shared_key: PathBuf,
    membership: PathBuf,
    registered_key: PathBuf,
}

/// What was dropped, which decides what has to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Dropped {
    radio: bool,
    membership: bool,
}

/// `POST /api/v1/network/fleet-leave`.
#[allow(clippy::result_large_err)]
pub async fn post_fleet_leave(
    State(state): State<AppState>,
    Json(body): Json<FleetLeaveRequest>,
) -> Result<Json<FleetLeft>, Response> {
    if !ados_protocol::armed::link_may_drop(state.state.snapshot_at()) {
        return Err(refuse(
            StatusCode::CONFLICT,
            "E_ARMED",
            "The drone is armed, or its armed state is not known. It stays in the fleet.",
        ));
    }
    let held = Held {
        node: state.pairing_paths.clone(),
        shared_key: keys::drone_key(),
        membership: PathBuf::from(MEMBERSHIP_FILE),
        registered_key: PathBuf::from(REGISTERED_KEY_FILE),
    };
    let from = body.gs_device_id.clone();
    let dropped = leave(held, body).await.map_err(|error| {
        tracing::error!(%error, "fleet_leave_failed");
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_LEAVE_FAILED",
            format!("The drone could not drop the fleet: {error}"),
        )
    })?;
    if dropped != Dropped::default() {
        tracing::warn!(gs_device_id = %from, ?dropped, "fleet_left_removed");
        tokio::spawn(stop_links(dropped));
    }
    Ok(Json(FleetLeft { left: true }))
}

/// Drop everything of the fleet of the station in `request`.
async fn leave(held: Held, request: FleetLeaveRequest) -> Result<Dropped, String> {
    let pairing = held.node.pairing_json.clone();
    let _lock = pairing_store::lock_writers(&pairing)
        .await
        .map_err(|e| e.to_string())?;
    offload(move || drop_fleet(&held, &request))
        .await
        .unwrap_or_else(|| Err("it stopped half way".into()))
}

/// [`leave`] under the pairing lock. What says whose the drone is goes last, so
/// that one which fails half way still knows what to drop when asked again.
fn drop_fleet(held: &Held, request: &FleetLeaveRequest) -> Result<Dropped, String> {
    let station = request.gs_device_id.as_str();
    let member = FleetMembership::load(&held.membership).is_some_and(|m| m.gs_device_id == station);
    let radio = holds_radio_key(held, request)?;
    if radio {
        for key in [
            held.node.wfb_key_dir.join("tx.key"),
            held.node.wfb_key_dir.join("rx.key"),
            held.shared_key.clone(),
        ] {
            remove(&key)?;
        }
    }
    // With another station's key in the radio, the address and the relay secret
    // are that station's.
    if radio || (member && !holds_any_radio_key(held)) {
        remove(&held.node.relay_secret)?;
        forget_address(&held.node.config)?;
    }
    let pairing = PairingDoc::read(&held.node.pairing_json)?;
    if pairing.paired && pairing.owner_id.as_deref() == Some(station) {
        pairing_store::clear(&held.node.pairing_json).map_err(|e| e.to_string())?;
    }
    if member {
        remove(&held.registered_key)?;
        remove(&held.membership)?;
    }
    Ok(Dropped {
        radio,
        membership: member,
    })
}

/// Whether the radio is on any fleet's key. One that cannot be looked at may be
/// there.
fn holds_any_radio_key(held: &Held) -> bool {
    [&held.node.wfb_key_dir.join("tx.key"), &held.shared_key]
        .into_iter()
        .any(|path| path.try_exists().unwrap_or(true))
}

/// Whether one of this drone's radio keys is the asking station's.
fn holds_radio_key(held: &Held, request: &FleetLeaveRequest) -> Result<bool, String> {
    let Some(name) = request.radio_key.as_deref() else {
        return Ok(false);
    };
    for path in [&held.node.wfb_key_dir.join("tx.key"), &held.shared_key] {
        match std::fs::read(path) {
            Ok(key) if fleet_key::name_of_drone_key(&key).as_deref() == Some(name) => {
                return Ok(true)
            }
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(format!("{}: {e}", path.display()))
            }
            _ => {}
        }
    }
    Ok(false)
}

/// Clear the drone's place in the fleet from the config. Auto-pair stays off:
/// it would bind the drone to the next ground station it hears.
fn forget_address(config: &Path) -> Result<(), String> {
    update_config(config, |root| {
        let wfb = section_path(root, &["video", "wfb"]);
        for key in [
            "fleet_channel",
            "fleet_id",
            "fleet_slot",
            "paired_at",
            "paired_with_device_id",
        ] {
            wfb.remove(key);
        }
        wfb.insert("auto_pair_enabled".into(), Yaml::Bool(false));
        Ok(())
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// Take the links down that ran on what was dropped, once the answer is out.
async fn stop_links(dropped: Dropped) {
    tokio::time::sleep(ANSWER_GRACE).await;
    if dropped.radio
        && !capture_systemctl(&["restart", RADIO_UNIT], RESTART_TIMEOUT)
            .await
            .is_ok()
    {
        tracing::warn!("fleet_leave_radio_restart_failed");
    }
    // A new join file saved its own network over this one.
    let joining = Path::new(PENDING_FILE).exists() || Path::new(MEMBERSHIP_FILE).exists();
    if dropped.membership && !joining {
        FleetNetwork::new(Arc::new(TokioCmdRunner))
            .forget_all()
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATION: &str = "station-0001";

    /// A key file of the drones of the fleet called `seed`, and its name.
    fn fleet(seed: u8) -> (Vec<u8>, String) {
        let key = [[seed; 32], [0; 32]].concat();
        let name = fleet_key::name_of_drone_key(&key).unwrap();
        (key, name)
    }

    /// A drone that joined the station `gs` on fleet `seed`, paired by `owner`.
    fn joined(dir: &Path, gs: &str, seed: u8, owner: &str) -> Held {
        let at = |name: &str| dir.join(name);
        let (key, _) = fleet(seed);
        let held = Held {
            node: PairingPaths {
                config: at("config.yaml"),
                pairing_json: at("pairing.json"),
                wfb_key_dir: at("wfb"),
                bind_state: at("bind-state.json"),
                profile_conf: at("profile.conf"),
                mesh_role: at("role"),
                relay_secret: at("relay-secret"),
            },
            shared_key: at("drone.key"),
            membership: at("membership.json"),
            registered_key: at("join.key"),
        };
        std::fs::create_dir_all(&held.node.wfb_key_dir).unwrap();
        for path in [
            held.node.wfb_key_dir.join("tx.key"),
            held.shared_key.clone(),
        ] {
            std::fs::write(path, &key).unwrap();
        }
        std::fs::write(&held.node.relay_secret, "secret").unwrap();
        std::fs::write(&held.registered_key, "key").unwrap();
        std::fs::write(
            &held.node.config,
            "agent:\n  name: north\nvideo:\n  wfb:\n    channel: 149\n    fleet_id: 7\n    \
             fleet_slot: 3\n    fleet_channel: 153\n    paired_with_device_id: station-0001\n",
        )
        .unwrap();
        pairing_store::pair_with(&held.node.pairing_json, owner, "key", 1.0).unwrap();
        FleetMembership {
            gs_device_id: gs.into(),
            gs_addr: [192, 168, 4, 1].into(),
            ssid: "ADOS".into(),
            gs_key: "0c".repeat(32),
            slot: 3,
            token_digest: "d".into(),
        }
        .store(&held.membership)
        .unwrap();
        held
    }

    fn request(seed: u8) -> FleetLeaveRequest {
        FleetLeaveRequest {
            gs_device_id: STATION.into(),
            radio_key: Some(fleet(seed).1),
        }
    }

    fn all_files(held: &Held) -> [PathBuf; 5] {
        [
            held.node.wfb_key_dir.join("tx.key"),
            held.shared_key.clone(),
            held.node.relay_secret.clone(),
            held.registered_key.clone(),
            held.membership.clone(),
        ]
    }

    #[tokio::test]
    async fn everything_the_join_wrote_goes_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let held = joined(dir.path(), STATION, 1, STATION);
        let dropped = leave(held.clone(), request(1)).await.unwrap();
        assert!(dropped.radio && dropped.membership);
        for path in all_files(&held) {
            assert!(!path.exists(), "{}", path.display());
        }
        assert!(!PairingDoc::read(&held.node.pairing_json).unwrap().paired);
        let config: Yaml =
            serde_norway::from_str(&std::fs::read_to_string(&held.node.config).unwrap()).unwrap();
        assert_eq!(config["agent"]["name"], "north");
        let left: Yaml =
            serde_norway::from_str("{channel: 149, auto_pair_enabled: false}").unwrap();
        assert_eq!(config["video"]["wfb"], left);

        // Asked again: still gone, and nothing is left to stop.
        assert_eq!(leave(held, request(1)).await, Ok(Dropped::default()));
    }

    #[tokio::test]
    async fn an_operators_own_pairing_stays() {
        let dir = tempfile::tempdir().unwrap();
        let held = joined(dir.path(), STATION, 1, "operator");
        leave(held.clone(), request(1)).await.unwrap();
        assert!(PairingDoc::read(&held.node.pairing_json).unwrap().paired);
        assert!(!held.membership.exists() && !held.shared_key.exists());
    }

    #[tokio::test]
    async fn a_drone_that_moved_to_another_station_keeps_everything_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let held = joined(dir.path(), "station-0002", 2, "station-0002");
        let before = std::fs::read(&held.node.config).unwrap();
        assert_eq!(
            leave(held.clone(), request(1)).await,
            Ok(Dropped::default())
        );
        assert!(all_files(&held).iter().all(|path| path.exists()));
        assert!(PairingDoc::read(&held.node.pairing_json).unwrap().paired);
        assert_eq!(std::fs::read(&held.node.config).unwrap(), before);
    }

    /// Bound over the radio to one station, it joined another over Wi-Fi that
    /// has no radio, and that one removes it.
    #[tokio::test]
    async fn another_stations_radio_survives_the_removal() {
        let dir = tempfile::tempdir().unwrap();
        for radio_key in [None, Some(fleet(1).1)] {
            let held = joined(dir.path(), STATION, 2, STATION);
            let before = std::fs::read(&held.node.config).unwrap();
            let request = FleetLeaveRequest {
                radio_key,
                ..request(1)
            };
            let dropped = leave(held.clone(), request).await.unwrap();
            assert!(!dropped.radio && dropped.membership);
            assert!(!held.membership.exists() && !held.registered_key.exists());
            assert!(!PairingDoc::read(&held.node.pairing_json).unwrap().paired);
            assert!(held.node.relay_secret.exists() && held.shared_key.exists());
            assert_eq!(std::fs::read(&held.node.config).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn a_member_without_any_radio_key_forgets_its_slot() {
        let dir = tempfile::tempdir().unwrap();
        let held = joined(dir.path(), STATION, 1, STATION);
        std::fs::remove_file(held.node.wfb_key_dir.join("tx.key")).unwrap();
        std::fs::remove_file(&held.shared_key).unwrap();
        leave(held.clone(), request(1)).await.unwrap();
        assert!(!held.node.relay_secret.exists());
        let config = std::fs::read_to_string(&held.node.config).unwrap();
        assert!(!config.contains("fleet_slot"), "{config}");
    }

    #[tokio::test]
    async fn a_drone_paired_by_radio_alone_drops_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let held = joined(dir.path(), STATION, 1, "operator");
        std::fs::remove_file(&held.membership).unwrap();
        let dropped = leave(held.clone(), request(1)).await.unwrap();
        assert!(dropped.radio && !dropped.membership);
        assert!(!held.shared_key.exists() && !held.node.relay_secret.exists());
    }

    #[tokio::test]
    async fn what_cannot_be_dropped_is_not_called_left() {
        let dir = tempfile::tempdir().unwrap();
        let held = joined(dir.path(), STATION, 1, STATION);
        std::fs::remove_file(&held.node.relay_secret).unwrap();
        std::fs::create_dir(&held.node.relay_secret).unwrap();
        assert!(leave(held.clone(), request(1)).await.is_err());
        assert!(held.membership.exists(), "it can be asked again");
    }
}
