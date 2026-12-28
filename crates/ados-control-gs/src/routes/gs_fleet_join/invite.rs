//! The join invite: which network its join file is for, and what the ground
//! station remembers of the file it minted last.
//!
//! The stored invite holds the token's digest, never the token, so it cannot be
//! turned back into a join file. Only this process writes it, under the fleet
//! registry's write lock, since an admission changes both.

use std::net::Ipv4Addr;
use std::path::Path;

use ados_control_core::routes::error::coded;
use ados_net::captive::AP_GATEWAY_IP;
use ados_net::fleet_router::{passphrase_at, FleetRouter, NOT_SET_UP};
use ados_protocol::fleet_join::secret_digest;
use ados_protocol::pairing_posture::constant_time_eq;
use axum::http::StatusCode;
use axum::response::Response;
use serde::{Deserialize, Serialize};

use super::desk::NetworkFacts;

/// A network drones can join the fleet over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InviteNetwork {
    /// This station's own hotspot.
    Hotspot,
    /// The operator's Wi-Fi router.
    Router,
}

/// What the join file says about the `wanted` network, or why no drone could
/// join over it. `router` is `None` while it is switched off; its passphrase is
/// kept at `router_psk`.
pub(super) fn network_facts(
    wanted: Option<InviteNetwork>,
    router: Option<FleetRouter>,
    router_psk: &Path,
    unpaired: bool,
    gs_device_id: String,
) -> Result<NetworkFacts, Response> {
    let usual = match router {
        Some(_) => InviteNetwork::Router,
        None => InviteNetwork::Hotspot,
    };
    match wanted.unwrap_or(usual) {
        InviteNetwork::Hotspot => hotspot_facts(gs_device_id),
        InviteNetwork::Router if unpaired => Err(coded(
            StatusCode::CONFLICT,
            "E_STATION_NOT_PAIRED",
            "Pair this ground station first. Anyone on the router's network could take it over otherwise.",
        )),
        InviteNetwork::Router => router_facts(router, router_psk, gs_device_id)
            .map_err(|why| coded(StatusCode::CONFLICT, "E_ROUTER_NOT_READY", why)),
    }
}

/// What the running hotspot broadcasts, or why no drone could join it.
fn hotspot_facts(gs_device_id: String) -> Result<NetworkFacts, Response> {
    let not_ready = |why: String| coded(StatusCode::CONFLICT, "E_HOTSPOT_NOT_READY", why);
    let hotspot = ados_net::managers::read_hotspot()
        .filter(|status| status.radios.iter().any(|radio| radio.up))
        .ok_or_else(|| {
            not_ready("The hotspot is not running. Turn it on before inviting drones.".into())
        })?;
    let psk = std::fs::read_to_string(ados_net::paths::AP_PASSPHRASE_PATH)
        .map_err(|e| not_ready(format!("The hotspot's passphrase cannot be read: {e}")))?;
    let country = ados_config::hotspot::ap_country().map_err(not_ready)?;
    Ok(NetworkFacts {
        ssid: hotspot.ssid,
        psk: psk.trim_end_matches(['\r', '\n']).to_string(),
        country,
        gs_device_id,
        gs_addr: AP_GATEWAY_IP,
    })
}

/// What drones need to join over `router`, or why they cannot, for the operator.
fn router_facts(
    router: Option<FleetRouter>,
    psk: &Path,
    gs_device_id: String,
) -> Result<NetworkFacts, String> {
    let router = router.ok_or(NOT_SET_UP)?;
    let station = router.station?;
    Ok(NetworkFacts {
        ssid: router.ssid,
        psk: passphrase_at(psk).ok_or(NOT_SET_UP)?,
        country: ados_config::hotspot::ap_country()?,
        gs_device_id,
        gs_addr: station.addr,
    })
}

/// `GET /api/v1/ground-station/fleet/invite`: the live invite without its
/// secrets.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct InviteView {
    /// Whether it still admits a new drone.
    pub active: bool,
    /// Unix seconds; `null` without an invite.
    pub expires_at: Option<u64>,
    /// The drones that used it, oldest first.
    pub joined: Vec<JoinedView>,
    pub max_uses: u8,
    pub uses: u8,
}

/// One drone that used the invite.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct JoinedView {
    pub at_ms: u64,
    pub device_id: String,
    pub name: String,
    pub slot: u8,
}

pub(super) fn invite_view(invite: Option<Invite>, now_ms: u64) -> InviteView {
    let Some(invite) = invite else {
        return InviteView {
            active: false,
            expires_at: None,
            joined: Vec::new(),
            max_uses: 0,
            uses: 0,
        };
    };
    InviteView {
        active: invite.active(now_ms),
        expires_at: Some(invite.expires_at),
        max_uses: invite.max_uses,
        uses: u8::try_from(invite.uses()).unwrap_or(u8::MAX),
        joined: invite
            .joined
            .into_iter()
            .map(|j| JoinedView {
                at_ms: j.at_ms,
                device_id: j.device_id,
                name: j.name,
                slot: j.slot,
            })
            .collect(),
    }
}

/// One drone that used the invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Joined {
    pub(super) device_id: String,
    pub(super) name: String,
    pub(super) slot: u8,
    pub(super) at_ms: u64,
    /// Whether it took one of the invite's uses. A drone that was already
    /// registered takes none.
    pub(super) used: bool,
}

/// Why a token does not admit a drone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenRefusal {
    /// There is no invite, or the token is not the one it was minted with.
    Unknown,
    Expired,
    /// Every use is taken.
    UsedUp,
}

impl TokenRefusal {
    pub(super) fn detail(self) -> &'static str {
        match self {
            Self::Unknown => {
                "This join file is not the one the ground station gave out last. Copy the newest one to the drone."
            }
            Self::Expired => "This join file has expired. Create a new one on the ground station.",
            Self::UsedUp => {
                "This join file has admitted as many drones as it may. Create a new one on the ground station."
            }
        }
    }
}

/// The live invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Invite {
    token_digest: String,
    /// This station's address as the join file names it. `None` in a file from
    /// before it was kept.
    pub(super) gs_addr: Option<Ipv4Addr>,
    /// Unix seconds.
    pub(super) expires_at: u64,
    pub(super) max_uses: u8,
    pub(super) joined: Vec<Joined>,
}

impl Invite {
    pub(super) fn new(token: &str, gs_addr: Ipv4Addr, expires_at: u64, max_uses: u8) -> Self {
        Self {
            token_digest: secret_digest(token),
            gs_addr: Some(gs_addr),
            expires_at,
            max_uses,
            joined: Vec::new(),
        }
    }

    /// The invite at `path`; `None` when there is none, or when it cannot be
    /// read, which admits nobody.
    pub(super) fn load(path: &Path) -> Option<Self> {
        let body = std::fs::read(path).ok()?;
        serde_json::from_slice(&body)
            .inspect_err(|e| tracing::warn!(error = %e, "fleet_invite_unreadable"))
            .ok()
    }

    pub(super) fn store(&self, path: &Path) -> std::io::Result<()> {
        ados_protocol::sidecar::write_json_atomic(path, self, 0o600)
    }

    pub(super) fn uses(&self) -> usize {
        self.joined.iter().filter(|j| j.used).count()
    }

    pub(super) fn active(&self, now_ms: u64) -> bool {
        !self.expired(now_ms) && self.uses() < usize::from(self.max_uses)
    }

    fn expired(&self, now_ms: u64) -> bool {
        now_ms / 1000 >= self.expires_at
    }

    /// Whether the invite counted `device_id` before, so that admitting it
    /// again takes no further use.
    fn counted(&self, device_id: &str) -> bool {
        self.joined
            .iter()
            .any(|j| j.used && j.device_id == device_id)
    }

    /// Judge `token` for `device_id`. The digests are compared in constant
    /// time. Only a drone new to both the fleet and this invite needs a free use.
    pub(super) fn judge(
        &self,
        token: &str,
        device_id: &str,
        registered: bool,
        now_ms: u64,
    ) -> Result<(), TokenRefusal> {
        let presented = secret_digest(token);
        if !constant_time_eq(presented.as_bytes(), self.token_digest.as_bytes()) {
            Err(TokenRefusal::Unknown)
        } else if self.expired(now_ms) {
            Err(TokenRefusal::Expired)
        } else if !registered
            && !self.counted(device_id)
            && self.uses() >= usize::from(self.max_uses)
        {
            Err(TokenRefusal::UsedUp)
        } else {
            Ok(())
        }
    }

    /// Note an admission, newest last, one row per drone.
    pub(super) fn note(&mut self, mut row: Joined) {
        row.used |= self.counted(&row.device_id);
        self.joined.retain(|j| j.device_id != row.device_id);
        self.joined.push(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

    fn row(device_id: &str, used: bool) -> Joined {
        Joined {
            device_id: device_id.into(),
            name: device_id.into(),
            slot: 1,
            at_ms: 0,
            used,
        }
    }

    #[test]
    fn a_drone_is_counted_once_however_often_it_comes_back() {
        let mut invite = Invite::new("token", ADDR, 100, 1);
        invite.note(row("drone-0001", true));
        invite.note(row("drone-0001", false));
        assert_eq!((invite.uses(), invite.joined.len()), (1, 1));
        assert_eq!(invite.judge("token", "drone-0001", false, 0), Ok(()));
        assert_eq!(
            invite.judge("token", "drone-0002", false, 0),
            Err(TokenRefusal::UsedUp)
        );
        assert_eq!(invite.judge("token", "drone-0002", true, 0), Ok(()));
    }

    #[test]
    fn the_stored_invite_holds_no_token_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet-invite.json");
        let token = "ab".repeat(32);
        let invite = Invite::new(&token, ADDR, 100, 24);
        invite.store(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains(&token));
        assert_eq!(Invite::load(&path), Some(invite));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "{").unwrap();
        assert_eq!(Invite::load(&path), None, "a damaged invite admits nobody");
    }
}
