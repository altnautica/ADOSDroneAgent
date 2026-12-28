//! `POST /api/v1/network/fleet-station`: this drone's ground station has a new
//! address on the network they share, and the drone remembers it.
//!
//! On a router the ground station's address can change. The drone registers
//! again at the address in its membership, so without this it would be lost the
//! next time its link comes back. The supervisor reads the membership at every
//! check and uses the new address from then on.
//!
//! Only the station the drone belongs to is heard, and only an address on the
//! drone's own network is taken. The membership is changed under the pairing's
//! writer lock, like every other change of it, so none is written back after a
//! removal.
//!
//! There is no armed check: the drone's links stay as they are.
//!
//! Every refusal is `{"error": "<code>", "detail": "<why>"}`.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use ados_control_core::pairing_store;
use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_protocol::fleet_join::{address_toward, FleetMembership, MEMBERSHIP_FILE};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::network_fleet_ap::refuse;

/// The `POST /network/fleet-station` body.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FleetStationRequest {
    /// The ground station that asks.
    pub gs_device_id: String,
    /// Its address now.
    pub gs_addr: Ipv4Addr,
}

/// `POST /network/fleet-station`: where the drone finds its ground station.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct FleetStation {
    pub gs_addr: Ipv4Addr,
}

/// Why the address was not taken.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    NotMember,
    AddressNotHere,
    Failed(String),
}

impl From<Refusal> for Response {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::NotMember => refuse(
                StatusCode::CONFLICT,
                "E_NOT_MEMBER",
                "This drone is not in that ground station's fleet.",
            ),
            Refusal::AddressNotHere => refuse(
                StatusCode::CONFLICT,
                "E_ADDRESS_NOT_HERE",
                "The address is not another device's on the drone's network.",
            ),
            Refusal::Failed(error) => {
                tracing::error!(%error, "fleet_station_failed");
                refuse(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "E_STATION_SAVE_FAILED",
                    format!("The drone could not save the address: {error}"),
                )
            }
        }
    }
}

/// `POST /api/v1/network/fleet-station`.
#[allow(clippy::result_large_err)]
pub async fn post_fleet_station(
    State(state): State<AppState>,
    Json(body): Json<FleetStationRequest>,
) -> Result<Json<FleetStation>, Response> {
    let station = follow(
        &state.pairing_paths.pairing_json,
        PathBuf::from(MEMBERSHIP_FILE),
        address_toward,
        body,
    )
    .await?;
    Ok(Json(station))
}

/// Take the address in `request` into the membership at `membership`.
/// `own_toward` answers this node's address on the network of another one.
async fn follow(
    pairing_json: &Path,
    membership: PathBuf,
    own_toward: fn(Ipv4Addr) -> Option<Ipv4Addr>,
    request: FleetStationRequest,
) -> Result<FleetStation, Refusal> {
    let _lock = pairing_store::lock_writers(pairing_json)
        .await
        .map_err(|e| Refusal::Failed(e.to_string()))?;
    offload(move || store_address(&membership, own_toward, &request))
        .await
        .unwrap_or_else(|| Err(Refusal::Failed("it stopped half way".into())))
}

/// [`follow`] under the pairing lock.
fn store_address(
    membership: &Path,
    own_toward: fn(Ipv4Addr) -> Option<Ipv4Addr>,
    request: &FleetStationRequest,
) -> Result<FleetStation, Refusal> {
    let gs_addr = request.gs_addr;
    let mut member = FleetMembership::load(membership)
        .filter(|m| m.gs_device_id == request.gs_device_id)
        .ok_or(Refusal::NotMember)?;
    // The first and the last address of the network belong to no device.
    if matches!(gs_addr.octets()[3], 0 | 255) || own_toward(gs_addr).is_none() {
        return Err(Refusal::AddressNotHere);
    }
    if member.gs_addr != gs_addr {
        let from = std::mem::replace(&mut member.gs_addr, gs_addr);
        member
            .store(membership)
            .map_err(|e| Refusal::Failed(e.to_string()))?;
        tracing::info!(%from, to = %gs_addr, "fleet_station_moved");
    }
    Ok(FleetStation { gs_addr })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATION: &str = "station-0001";
    const OWN: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 21);
    const OLD: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 10);

    /// A drone at [`OWN`], as `address_toward` answers there.
    fn own_toward(gs: Ipv4Addr) -> Option<Ipv4Addr> {
        (gs != OWN && gs.octets()[..3] == OWN.octets()[..3]).then_some(OWN)
    }

    fn member() -> FleetMembership {
        FleetMembership {
            gs_device_id: STATION.into(),
            gs_addr: OLD,
            gs_key: "0c".repeat(32),
            ssid: "Field".into(),
            slot: 3,
            token_digest: "d".into(),
        }
    }

    async fn ask(dir: &Path, station: &str, gs_addr: Ipv4Addr) -> Result<FleetStation, Refusal> {
        let request = FleetStationRequest {
            gs_device_id: station.into(),
            gs_addr,
        };
        let membership = dir.join("membership.json");
        follow(&dir.join("pairing.json"), membership, own_toward, request).await
    }

    async fn code(refusal: Refusal) -> (u16, String) {
        let response = Response::from(refusal);
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        (status, body["error"].as_str().unwrap().to_string())
    }

    #[tokio::test]
    async fn only_the_address_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("membership.json");
        member().store(&path).unwrap();
        let gs_addr = Ipv4Addr::new(192, 168, 50, 11);
        let answer = ask(dir.path(), STATION, gs_addr).await.unwrap();
        assert_eq!(
            serde_json::to_value(answer).unwrap(),
            serde_json::json!({"gs_addr": "192.168.50.11"})
        );
        let expected = FleetMembership {
            gs_addr,
            ..member()
        };
        assert_eq!(FleetMembership::load(&path), Some(expected));
    }

    #[tokio::test]
    async fn a_refused_address_leaves_the_membership_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("membership.json");
        let new = Ipv4Addr::new(192, 168, 50, 11);
        let not_member = (409, "E_NOT_MEMBER".to_string());
        let refused = ask(dir.path(), STATION, new).await.unwrap_err();
        assert_eq!(code(refused).await, not_member);
        assert!(!path.exists(), "none is made up");

        member().store(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let refused = ask(dir.path(), "station-0002", new).await.unwrap_err();
        assert_eq!(code(refused).await, not_member);
        for elsewhere in [
            Ipv4Addr::new(192, 168, 51, 11),
            Ipv4Addr::new(192, 168, 50, 0),
            Ipv4Addr::new(192, 168, 50, 255),
            Ipv4Addr::UNSPECIFIED,
            OWN,
        ] {
            let refused = ask(dir.path(), STATION, elsewhere).await.unwrap_err();
            assert_eq!(
                code(refused).await,
                (409, "E_ADDRESS_NOT_HERE".into()),
                "{elsewhere}"
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn the_address_it_has_is_not_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("membership.json");
        // Not the form `store` writes, so a rewrite would show.
        let compact = serde_json::to_vec(&member()).unwrap();
        std::fs::write(&path, &compact).unwrap();
        let answer = ask(dir.path(), STATION, OLD).await;
        assert_eq!(answer, Ok(FleetStation { gs_addr: OLD }));
        assert_eq!(std::fs::read(&path).unwrap(), compact);
    }
}
