//! Admitting a drone: who may ask, what proves it, and what is written.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ados_control_core::auth::{PeerKey, RateLimiter};
use ados_groundlink::{is_valid_device_id, FleetRegistry, FleetSlot};
use ados_link_model::join_seal::{relay_proof, StationKey};
use ados_net::captive::AP_GATEWAY_IP;
use ados_protocol::fleet_join::{
    mint_token, JoinAnswer, JoinChallenge, JoinFile, JoinRadio, JoinReply, JoinRequest,
    SealedAnswer, SealedJoin, JOIN_FILE_VERSION,
};
use ados_protocol::pairing_posture::constant_time_eq;
use axum::http::StatusCode;

use super::invite::{Invite, Joined, TokenRefusal};
use super::refusal::Refusal;
use crate::routes::gs_fleet_select::keep_only_drone;
use crate::routes::gs_wfb_pair::fleet_registry_write;

/// Refused joins one address may make a minute. A waiting drone asks every
/// three seconds, so it stays under this however long it is refused.
const FAILURES_PER_MINUTE: u32 = 40;

/// What a drone that joined before, and has only its key to show, is told once
/// this station does not know it any more.
const NOT_A_MEMBER: &str = "This drone is no longer in the ground station's fleet. Create a new join file and copy it to the drone.";

/// The longest name kept for a drone, in characters.
const NAME_MAX_CHARS: usize = 48;

/// The pairing keys accepted, by length: it goes into request headers and is
/// what every call to the drone is trusted on.
const KEY_LEN: std::ops::RangeInclusive<usize> = 16..=128;

/// How long a challenge may be answered. A drone answers at once; the rest is
/// for a network in trouble.
const CHALLENGE_MS: u64 = 30_000;

/// What a join file says about the network drones join over.
#[derive(Clone)]
pub struct NetworkFacts {
    pub ssid: String,
    pub psk: String,
    pub country: String,
    pub gs_device_id: String,
    /// This station's address on that network.
    pub gs_addr: Ipv4Addr,
}

/// Every address of this station drones may join at, asked for each join.
type Stations = Box<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>;

/// The BSSIDs of the hotspot radios that are up, in radio order.
type UpBssids = Box<dyn Fn() -> Vec<String> + Send + Sync>;

/// The fleet's radio key and address and the channel the registered drone is
/// served on, `None` while this station holds no key.
type FleetRadio = Box<dyn Fn(&FleetSlot) -> Option<JoinRadio> + Send + Sync>;

/// Admits drones against the registry and the live invite. Every method reads
/// and writes files, so an async caller runs it off the reactor.
pub struct JoinDesk {
    registry: PathBuf,
    invite: PathBuf,
    stations: Stations,
    bssids: UpBssids,
    radio: FleetRadio,
    failures: RateLimiter,
    /// The secret half of the key every join is sealed to.
    station_key: PathBuf,
    /// The live challenge of each address, and when it was given. One each, so a
    /// caller can neither collect them nor fill this up.
    challenges: Mutex<HashMap<Ipv4Addr, (String, u64)>>,
}

impl JoinDesk {
    pub fn new(
        registry: PathBuf,
        invite: PathBuf,
        station_key: PathBuf,
        stations: impl Fn() -> Vec<Ipv4Addr> + Send + Sync + 'static,
        bssids: impl Fn() -> Vec<String> + Send + Sync + 'static,
        radio: impl Fn(&FleetSlot) -> Option<JoinRadio> + Send + Sync + 'static,
    ) -> Self {
        Self {
            registry,
            invite,
            stations: Box::new(stations),
            bssids: Box::new(bssids),
            radio: Box::new(radio),
            failures: RateLimiter::new(FAILURES_PER_MINUTE, Duration::from_secs(60)),
            station_key,
            challenges: Mutex::default(),
        }
    }

    pub(super) fn invite_path(&self) -> &Path {
        &self.invite
    }

    pub(super) fn registry_path(&self) -> &Path {
        &self.registry
    }

    /// End the hotspot's first-boot trust once a drone is registered, however it
    /// got here (see `ados_protocol::pairing_posture::hotspot_serves_fleet`).
    /// Minting an invite does the same.
    pub(super) fn guard_hotspot(&self) -> std::io::Result<()> {
        let _write = fleet_registry_write();
        if self.station_key.exists() || FleetRegistry::load(&self.registry).is_empty() {
            return Ok(());
        }
        StationKey::load_or_create(&self.station_key).map(drop)
    }

    /// Mint a join file, replacing any earlier invite.
    pub fn mint(
        &self,
        network: NetworkFacts,
        hours: u32,
        max_uses: u8,
        now_ms: u64,
    ) -> std::io::Result<JoinFile> {
        let token = mint_token()?;
        let expires_at = now_ms / 1000 + u64::from(hours) * 3600;
        let _write = fleet_registry_write();
        let key = StationKey::load_or_create(&self.station_key)?;
        Invite::new(&token, network.gs_addr, expires_at, max_uses).store(&self.invite)?;
        Ok(JoinFile {
            v: JOIN_FILE_VERSION,
            ssid: network.ssid,
            psk: network.psk,
            country: network.country,
            gs_device_id: network.gs_device_id,
            gs_addr: network.gs_addr,
            gs_key: hex::encode(key.public()),
            token,
            expires_at,
            max_uses,
        })
    }

    /// The caller's address and the one it reached, when it is on a fleet
    /// network and may still ask.
    fn heard(
        &self,
        peer: Option<IpAddr>,
        local: Option<IpAddr>,
    ) -> Result<(Ipv4Addr, Ipv4Addr), Refusal> {
        let (addr, station) = self
            .fleet_caller(peer, local)
            .ok_or(Refusal::NotOnFleetNetwork)?;
        if self.failures.exhausted(PeerKey::of(Some(addr.into()))) {
            return Err(Refusal::TooMany);
        }
        Ok((addr, station))
    }

    /// The value the caller's next join has to be sealed under, replacing the
    /// one it was given before.
    pub fn challenge(
        &self,
        peer: Option<IpAddr>,
        local: Option<IpAddr>,
        now_ms: u64,
    ) -> Result<JoinChallenge, Refusal> {
        let (addr, _) = self.heard(peer, local)?;
        let challenge = mint_token().map_err(|_| Refusal::Store)?;
        self.challenges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(addr, (challenge.clone(), now_ms));
        Ok(JoinChallenge {
            v: JOIN_FILE_VERSION,
            challenge,
        })
    }

    /// Open the join `message` from `peer`, which reached this station on
    /// `local`, judge it and seal the answer. An error is a join nobody opened,
    /// so there is no key to seal the refusal with.
    ///
    /// The drone's address is `peer`. The body has to name the same one: a
    /// caller that passes another drone's join on would otherwise become that
    /// drone. `live` says whether a registered drone answers at its address
    /// right now; `may_fly` whether one is heard on the radio and not known to be
    /// disarmed.
    pub fn answer(
        &self,
        peer: Option<IpAddr>,
        local: Option<IpAddr>,
        message: &SealedJoin,
        live: &dyn Fn(&str) -> bool,
        may_fly: &dyn Fn(&str) -> bool,
        now_ms: u64,
    ) -> Result<(StatusCode, SealedAnswer), Refusal> {
        let (addr, station) = self.heard(peer, local)?;
        // Taken, not read: a challenge admits one join, whatever comes of it.
        let given = self
            .challenges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&addr)
            .filter(|(_, at)| now_ms.abs_diff(*at) <= CHALLENGE_MS);
        let Some((challenge, _)) = given else {
            return Err(Refusal::Challenge);
        };
        let key = StationKey::load(&self.station_key).map_err(|e| {
            tracing::error!(error = %e, "fleet_station_key_unreadable");
            Refusal::Store
        })?;
        let opened = key.and_then(|key| {
            let (request, answer) = key.open(message, &challenge).ok()?;
            Some((key, request, answer))
        });
        let Some((key, request, answer)) = opened else {
            self.count_failure(addr);
            tracing::warn!(%addr, "fleet_join_unreadable");
            return Err(Refusal::Seal);
        };
        let proves_relay = |secret: &str| {
            let expected = relay_proof(secret, key.public(), &challenge);
            request
                .relay_proof
                .as_deref()
                .is_some_and(|proof| constant_time_eq(proof.as_bytes(), expected.as_bytes()))
        };
        let outcome = if request.addr == addr {
            let caller = (addr, station);
            self.admit(caller, &request, &proves_relay, live, may_fly, now_ms)
        } else {
            tracing::warn!(%addr, named = %request.addr, "fleet_join_from_another_address");
            Err(Refusal::Challenge)
        };
        let (status, reply) = match outcome {
            Ok(admitted) => (StatusCode::OK, JoinReply::Admitted(admitted)),
            Err(refusal) => (refusal.status(), JoinReply::Refused(refusal.body())),
        };
        Ok((status, answer.seal(&reply)))
    }

    fn count_failure(&self, addr: Ipv4Addr) {
        self.failures.check(PeerKey::of(Some(addr.into())));
    }

    /// Judge an opened join from `caller`, the drone's address and the one it
    /// reached this station on, and register the drone when it is admitted.
    /// `proves_relay` says whether the join proves that the drone holds the given
    /// relay secret; `live` and `may_fly` as in [`Self::answer`].
    pub(super) fn admit(
        &self,
        caller @ (addr, _): (Ipv4Addr, Ipv4Addr),
        request: &JoinRequest,
        proves_relay: &dyn Fn(&str) -> bool,
        live: &dyn Fn(&str) -> bool,
        may_fly: &dyn Fn(&str) -> bool,
        now_ms: u64,
    ) -> Result<JoinAnswer, Refusal> {
        let outcome = self.register(caller, request, proves_relay, live, may_fly, now_ms);
        match &outcome {
            Ok(answer) => tracing::info!(
                device_id = %request.device_id, slot = answer.slot, %addr, "fleet_drone_joined"
            ),
            Err(refusal) => {
                if matches!(
                    refusal,
                    Refusal::Token(_) | Refusal::Field(_) | Refusal::Registered { .. }
                ) {
                    self.count_failure(addr);
                }
                // The id is quoted, not trusted: it may be anything here.
                tracing::warn!(
                    device_id = ?request.device_id, %addr, ?refusal, "fleet_join_refused"
                );
            }
        }
        outcome
    }

    /// The caller's address and this station's, when it is a client of a network
    /// the fleet uses: it reached one of this station's addresses there and is
    /// in the same /24. A request that came through a proxy or a tunnel arrives
    /// from loopback, and one from a LAN that happens to share the numbering
    /// arrives on another address.
    fn fleet_caller(
        &self,
        peer: Option<IpAddr>,
        local: Option<IpAddr>,
    ) -> Option<(Ipv4Addr, Ipv4Addr)> {
        let v4 = |ip: Option<IpAddr>| match ip?.to_canonical() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        };
        let (peer, local) = (v4(peer)?, v4(local)?);
        let subnet = |ip: Ipv4Addr| u32::from(ip) >> 8;
        (peer != local && subnet(peer) == subnet(local) && (self.stations)().contains(&local))
            .then_some((peer, local))
    }

    fn register(
        &self,
        (addr, station): (Ipv4Addr, Ipv4Addr),
        request: &JoinRequest,
        proves_relay: &dyn Fn(&str) -> bool,
        live: &dyn Fn(&str) -> bool,
        may_fly: &dyn Fn(&str) -> bool,
        now_ms: u64,
    ) -> Result<JoinAnswer, Refusal> {
        let id = request.device_id.as_str();
        if !is_valid_device_id(id) {
            return Err(Refusal::Field("device_id"));
        }
        if !KEY_LEN.contains(&request.api_key.len())
            || !request.api_key.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Refusal::Field("api_key"));
        }
        let name = clean_name(&request.name).ok_or(Refusal::Field("name"))?;

        let _write = fleet_registry_write();
        let mut registry = FleetRegistry::load(&self.registry);
        let entry = registry.slots().find(|entry| entry.device_id == id);
        let registered = entry.is_some();
        let known_key = [Some(&request.api_key), request.registered_key.as_ref()]
            .into_iter()
            .flatten()
            .any(|key| registry.recognises(id, key));
        // Only for an entry that never had a key. The secret crossed the radio
        // once, so it never stands in for a key only the drone and this station
        // have seen, nor for a drone that is in the air.
        let by_relay = !known_key
            && entry
                .filter(|entry| entry.key_digest.is_none())
                .and_then(|entry| entry.relay_secret.as_deref())
                .is_some_and(proves_relay);
        if by_relay && may_fly(id) {
            return Err(Refusal::InFlight);
        }
        let proven = known_key || by_relay;

        let mut invite = Invite::load(&self.invite);
        let token = match &invite {
            Some(invite) => invite.judge(&request.token, id, registered, now_ms),
            None => Err(TokenRefusal::Unknown),
        };
        match entry.filter(|_| !proven) {
            // A token lets a new drone in. It never replaces one that is here:
            // everyone who holds a join file has it.
            Some(entry) => {
                return Err(Refusal::Registered {
                    name: entry.name.clone().unwrap_or_else(|| id.to_string()),
                    device_id: id.to_string(),
                    needs_file: token.is_err(),
                })
            }
            None if registered => {}
            None => token.map_err(|refused| {
                Refusal::Token(if request.token.is_empty() {
                    NOT_A_MEMBER
                } else {
                    refused.detail()
                })
            })?,
        }

        // A copied card brings the original's key along, so no proof tells the
        // two apart. The original answering at its own address does. A drone
        // that moved is silent at the old one within seconds, and asks again.
        let elsewhere = entry
            .and_then(|entry| entry.lan.as_ref())
            .map(|lan| lan.addr)
            .filter(|held| *held != addr);
        if let Some(held) = elsewhere.filter(|_| live(id)) {
            return Err(Refusal::InUse(held));
        }
        // A silent owner's lease ran out and `register_lan` drops its link. One
        // that answers still has the address, so the caller made it up.
        let holder = registry
            .slots()
            .filter(|other| other.device_id != id)
            .find(|other| other.lan.as_ref().is_some_and(|lan| lan.addr == addr));
        if let Some(holder) = holder.filter(|holder| live(&holder.device_id)) {
            let name = holder.name.as_ref().unwrap_or(&holder.device_id);
            return Err(Refusal::AddressInUse(name.clone()));
        }

        let before = registry.clone();
        let slot = registry
            .allocate(id)
            .ok_or_else(|| Refusal::FleetFull(registry.full_message()))?;
        registry.register_lan(id, addr, &request.api_key);
        if let Some(entry) = registry.entry_mut(id) {
            // A name the operator gave stays.
            entry.name.get_or_insert_with(|| name.clone());
        }

        let stored = |e: std::io::Error| {
            tracing::error!(error = %e, "fleet_join_persist_failed");
            Refusal::Store
        };
        // The invite first: a crash between the two writes then leaves a use
        // counted for a drone that asks again and is not counted twice, where
        // the other order would leave a drone admitted for free.
        if let (Ok(()), Some(invite)) = (token, invite.as_mut()) {
            invite.note(Joined {
                device_id: id.to_string(),
                name,
                slot,
                at_ms: now_ms,
                used: !registered,
            });
            invite.store(&self.invite).map_err(stored)?;
        }
        if registry != before {
            keep_only_drone(&self.registry, &before, &registry);
            registry.persist(&self.registry).map_err(stored)?;
        }
        // Only a drone on the hotspot has one of its radios to prefer.
        let bssid = (station == AP_GATEWAY_IP)
            .then(|| assigned_bssid(slot, (self.bssids)()))
            .flatten();
        Ok(JoinAnswer {
            slot,
            bssid,
            radio: registry.entry_mut(id).and_then(|entry| (self.radio)(entry)),
        })
    }
}

/// The hotspot radio `slot` should prefer: the radios that are up take turns by
/// slot number. `None` when there is no choice to make.
fn assigned_bssid(slot: u8, mut up: Vec<String>) -> Option<String> {
    if up.len() < 2 {
        return None;
    }
    let turn = usize::from(slot.saturating_sub(1)) % up.len();
    Some(up.swap_remove(turn))
}

/// `name` as it is shown: trimmed, one line, not empty and not overlong.
pub(super) fn clean_name(name: &str) -> Option<String> {
    let name = name.trim();
    let usable = !name.is_empty()
        && name.chars().count() <= NAME_MAX_CHARS
        && !name.chars().any(char::is_control);
    usable.then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_take_turns_over_the_radios_that_are_up() {
        let radios = || vec!["aa".to_string(), "bb".to_string()];
        let turns: Vec<_> = (1..=4).map(|s| assigned_bssid(s, radios())).collect();
        let named = |s: &str| Some(s.to_string());
        assert_eq!(turns, [named("aa"), named("bb"), named("aa"), named("bb")]);
        assert_eq!(assigned_bssid(1, vec!["aa".into()]), None);
        assert_eq!(assigned_bssid(1, Vec::new()), None);
    }

    #[test]
    fn a_name_is_one_short_line() {
        assert_eq!(clean_name(" North 1 ").as_deref(), Some("North 1"));
        assert_eq!(clean_name("  "), None);
        assert_eq!(clean_name("a\nb"), None);
        assert_eq!(clean_name(&"x".repeat(NAME_MAX_CHARS + 1)), None);
    }
}
