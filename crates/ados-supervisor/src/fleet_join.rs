//! The drone's half of a zero-touch fleet join: from a file on the boot
//! partition to a slot in a ground station's fleet, with nobody at the drone.
//!
//! At start the supervisor takes the join file off the boot partition
//! ([`files::take_boot_file`]). While it holds one it saves the fleet's
//! network, waits for an address on it, moving over from another saved Wi-Fi
//! when it has to ([`switch`]), and asks the ground station for a slot,
//! at one fixed pace and without giving up: a refusal is something an operator
//! may still fix at the ground station. The file is deleted once the drone is
//! registered.
//!
//! The network is the ground station's own hotspot or the operator's router. The
//! file and the join are the same for both. It is shared with everyone who holds
//! a join file, so every exchange is sealed with the public key the file named
//! (`ados_link_model::join_seal`). The drone keeps that key with its membership.
//!
//! A registered drone keeps no token. It registers again whenever something the
//! ground station holds went stale (its address on the network, its pairing
//! key), when its Wi-Fi link was lost and came back, once after every start and
//! every [`REFRESH`], and proves itself with
//! the key it registered before, or with the relay secret when it is known to the
//! ground station over the radio only. The answer brings the fleet's radio key each
//! time, so a drone on the network also follows a key the ground station got or
//! replaced after it joined.
//!
//! ## What a registration writes
//!
//! The pairing is written first, since the ground station calls the drone with
//! that key from the moment it answers. Then the radio key and the slot, the
//! membership record and last the deletion of the join file. A crash in between leaves the file,
//! and asking again with it gives the same slot.
//!
//! From before it asks until all of that is written the supervisor holds the
//! pairing's writer lock. `ados-control` takes the same lock to drop the fleet
//! when the ground station removes the drone, so a removal waits for a join that
//! is finishing and then finds all of it, and none is written after a removal.
//!
//! An unpaired node belongs to nobody: when the pairing goes, so does the
//! membership.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ados_control_core::pairing_store::{self, PairingDoc};
use ados_protocol::fleet_join::{
    default_hostname, is_image_hostname, secret_digest, FleetMembership, JoinFile, JoinRadio,
    JoinState, JoinStatus, JOIN_PORT,
};
use async_trait::async_trait;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::bind::orchestrator::BindOrchestrator;

mod ask;
pub mod files;
mod host;
mod record;
mod standing;
mod switch;
#[cfg(test)]
mod tests;

pub use files::JoinPaths;
pub use host::{rename_host, SystemHost};

use ask::{Proof, Reply, Station};
use standing::{no_answer, Standing};
use switch::Switch;

/// The pace of every attempt, admitted or not.
pub const RETRY: Duration = Duration::from_secs(3);

/// How often a registered drone asks again though nothing on its side changed.
pub const REFRESH: Duration = Duration::from_secs(300);

/// What the join does to the machine it runs on.
#[async_trait]
pub trait JoinHost: Send + Sync {
    fn device_id(&self) -> String;
    fn hostname(&self) -> String;
    async fn set_hostname(&self, name: &str);
    /// Save the fleet's network, in range or not.
    async fn save_network(&self, file: &JoinFile) -> Result<(), String>;
    /// Whether the aircraft may lose one of its links for a moment now.
    async fn link_may_drop(&self) -> bool;
    /// Whether the node's Wi-Fi is on the saved network.
    async fn on_fleet_network(&self) -> bool;
    /// Whether a scan finds the network `ssid`.
    async fn network_in_range(&self, ssid: &str) -> bool;
    /// Leave the Wi-Fi the node is on for the saved network.
    async fn activate_network(&self) -> Result<(), String>;
    /// Set one key of the node's config.
    async fn write_config(&self, key: &str, value: serde_json::Value) -> Result<(), String>;
    /// Bring the regulatory domain in line with the config now.
    async fn apply_country(&self);
    /// This node's address on the network that holds `gs_addr`.
    fn address_toward(&self, gs_addr: Ipv4Addr) -> Option<Ipv4Addr>;
    /// A number that changes whenever the Wi-Fi link was lost or came back,
    /// however short that was. `None` when it cannot be read.
    fn link_epoch(&self) -> Option<u64>;
    /// Hold the node to the radio `bssid` of the ground station's hotspot and
    /// move there; on a router none is assigned. `false` while the aircraft may
    /// not lose its link for the moment that takes.
    async fn settle_on(&self, bssid: &str) -> bool;
    /// Run the long-range radio on the key and address the ground station
    /// `gs_device_id` gave this drone with `slot`; one that already does is left
    /// alone. `false` while that has to wait: the drone has no such radio, or
    /// may not lose its link now.
    async fn install_radio(&self, gs_device_id: &str, slot: u8, radio: &JoinRadio) -> bool;
    /// Where the ground station at `gs_addr` answers.
    fn endpoint(&self, gs_addr: Ipv4Addr) -> SocketAddr {
        SocketAddr::from((gs_addr, JOIN_PORT))
    }
}

/// What the ground station holds about this drone.
#[derive(PartialEq, Eq)]
struct Registered {
    addr: Ipv4Addr,
    key: String,
    /// The Wi-Fi link it was told over. While that was down the ground station
    /// may have given the address to another drone and dropped this one's.
    link: Option<u64>,
}

/// The radio setup the ground station gave this drone.
struct GivenRadio {
    gs_device_id: String,
    slot: u8,
    radio: JoinRadio,
}

/// The join of this node.
pub struct Joiner<H> {
    paths: JoinPaths,
    host: Arc<H>,
    /// The token digest of the join file whose network, country and hostname
    /// are in place.
    prepared: Option<String>,
    /// The move from another saved Wi-Fi to that network.
    switch: Switch,
    /// What the ground station was last told, since this process started.
    registered: Option<Registered>,
    /// When it was told.
    registered_at: Instant,
    /// The long-range radio setup still to install.
    given_radio: Option<GivenRadio>,
    /// The hotspot radio still to move to.
    radio: Option<String>,
    /// Why the file on the boot partition was not taken.
    boot_refusal: Option<String>,
    /// What was last logged.
    last: Option<Standing>,
}

impl<H: JoinHost + 'static> Joiner<H> {
    pub fn new(paths: JoinPaths, host: H) -> Self {
        Self {
            paths,
            host: Arc::new(host),
            prepared: None,
            switch: Switch::new(),
            registered: None,
            registered_at: Instant::now(),
            given_radio: None,
            radio: None,
            boot_refusal: None,
            last: None,
        }
    }

    /// Take the join file off the boot partition, when there is one.
    pub fn take_boot_file(&mut self) {
        self.boot_refusal = files::take_boot_file(&self.paths).err();
    }

    /// One attempt, or one check that the ground station's record still holds.
    /// Publishes and returns where the join stands; `None` on a node that has
    /// neither a join file nor a fleet.
    pub async fn step(&mut self) -> Option<JoinStatus> {
        // `ados-control` clears both files when the ground station removes the
        // drone: nothing of that fleet may be put in place after that.
        if !self.paths.pending.exists() && FleetMembership::load(&self.paths.membership).is_none() {
            self.forget();
        }
        self.install_waiting_radio().await;
        let standing = match JoinFile::read(&self.paths.pending) {
            Ok(file) => Some(self.join(&file).await),
            Err(why) if self.paths.pending.exists() => Some(Standing::unusable(format!(
                "{why}. Copy a new one to the drone."
            ))),
            Err(_) => match FleetMembership::load(&self.paths.membership) {
                Some(member) => self.keep(member).await,
                None => self.boot_refusal.clone().map(Standing::unusable),
            },
        };
        if let Some(bssid) = &self.radio {
            if self.host.settle_on(bssid).await {
                self.radio = None;
            }
        }
        self.publish(standing)
    }

    /// Work on the join file the drone holds.
    async fn join(&mut self, file: &JoinFile) -> Standing {
        let joining = |why: String| Standing::of_file(file, JoinState::Joining, why);
        let digest = secret_digest(&file.token);
        if self.prepared.as_ref() != Some(&digest) {
            if let Err(why) = self.prepare(file).await {
                return joining(why);
            }
            self.prepared = Some(digest.clone());
            self.switch.restart(digest.clone());
        }
        self.switch.collect(&file.ssid).await;
        // An address the node has now may be gone a moment later.
        if self.switch.is_moving() {
            return joining(self.switch.waiting(file));
        }
        let Some(addr) = self.host.address_toward(file.gs_addr) else {
            self.switch
                .look(&self.host, &self.paths.pending, &file.ssid);
            return joining(self.switch.waiting(file));
        };
        let _lock = match self.lock().await {
            Ok(lock) => lock,
            Err(why) => return joining(why),
        };
        let member = FleetMembership::load(&self.paths.membership);
        let key = match self.join_key(file, member.as_ref()) {
            Ok(key) => key,
            Err(why) => return joining(why),
        };
        let link = self.host.link_epoch();
        // The key registered before is this ground station's business only.
        let registered_key = member
            .filter(|m| m.gs_device_id == file.gs_device_id)
            .and_then(|_| files::read_key(&self.paths.key));
        match self
            .ask(
                &Station {
                    addr: file.gs_addr,
                    key: &file.gs_key,
                },
                addr,
                Proof {
                    api_key: &key,
                    token: &file.token,
                    registered_key,
                },
            )
            .await
        {
            Reply::Admitted(answer) => {
                self.switch.reached();
                let member = FleetMembership {
                    gs_device_id: file.gs_device_id.clone(),
                    gs_addr: file.gs_addr,
                    gs_key: file.gs_key.clone(),
                    ssid: file.ssid.clone(),
                    slot: answer.slot,
                    token_digest: digest,
                };
                let told = Registered { addr, key, link };
                match self.complete(&member, answer.radio, told).await {
                    Ok(()) => {
                        self.radio = answer.bssid;
                        Standing::of_member(&member, JoinState::Joined, None)
                    }
                    Err(why) => joining(why),
                }
            }
            Reply::Refused(why) => {
                self.switch.reached();
                Standing::of_file(file, JoinState::Refused, why)
            }
            Reply::Unsealed(why) => self.not_reached(file, JoinState::Refused, why),
            Reply::Silent => self.not_reached(file, JoinState::Joining, no_answer(file.gs_addr)),
        }
    }

    /// Nobody proved to be the ground station at its address. `state` and `why`
    /// say so, unless the drone is not on the fleet's network at all.
    fn not_reached(&mut self, file: &JoinFile, state: JoinState, why: String) -> Standing {
        self.switch
            .look(&self.host, &self.paths.pending, &file.ssid);
        if self.switch.is_elsewhere() {
            Standing::of_file(file, JoinState::Joining, self.switch.waiting(file))
        } else {
            Standing::of_file(file, state, why)
        }
    }

    /// Everything the drone needs before it can reach the network.
    async fn prepare(&self, file: &JoinFile) -> Result<(), String> {
        if is_image_hostname(&self.host.hostname()) {
            if let Some(name) = default_hostname(&self.host.device_id()) {
                self.host.set_hostname(&name).await;
            }
        }
        // The domain the reconciler holds the node to, not the operating region:
        // that one would also limit the long-range radio.
        self.host
            .write_config("network.reg_reconciler.domain", file.country.clone().into())
            .await
            .map_err(|e| format!("The Wi-Fi country could not be saved: {e}"))?;
        self.host.apply_country().await;
        self.host.save_network(file).await
    }

    /// The pairing key to register: the one the node is paired on, so nobody
    /// who holds it is locked out, else one minted for this join and kept until
    /// it is answered. A node still paired to a former fleet's ground station
    /// gets a new one, because that station keeps the old.
    fn join_key(
        &self,
        file: &JoinFile,
        member: Option<&FleetMembership>,
    ) -> Result<String, String> {
        let pairing = PairingDoc::read(&self.paths.pairing)
            .map_err(|e| format!("The pairing state cannot be read: {e}"))?;
        let paired = pairing.api_key.filter(|_| pairing.paired);
        let former_owner = member.is_some_and(|m| {
            m.gs_device_id != file.gs_device_id
                && pairing.owner_id.as_deref() == Some(m.gs_device_id.as_str())
        });
        if let Some(key) = paired.as_ref().filter(|_| !former_owner) {
            return Ok(key.clone());
        }
        match files::read_key(&self.paths.key).filter(|key| paired.as_ref() != Some(key)) {
            Some(key) => Ok(key),
            None => {
                let key = pairing_store::generate_api_key()
                    .map_err(|e| format!("No pairing key could be made: {e}"))?;
                files::store_key(&self.paths.key, &key)?;
                Ok(key)
            }
        }
    }

    /// Keep the ground station's record of a registered drone true. `None` once
    /// the node was unpaired, which ends the membership.
    async fn keep(&mut self, mut member: FleetMembership) -> Option<Standing> {
        let joined = |member: &FleetMembership, reason: Option<String>| {
            Some(Standing::of_member(member, JoinState::Joined, reason))
        };
        let key = match PairingDoc::read(&self.paths.pairing) {
            Err(e) => {
                return joined(
                    &member,
                    Some(format!("The pairing state cannot be read: {e}")),
                )
            }
            Ok(PairingDoc {
                paired: true,
                api_key: Some(key),
                ..
            }) => key,
            Ok(_) => {
                self.leave();
                return None;
            }
        };
        let Some(addr) = self.host.address_toward(member.gs_addr) else {
            self.registered = None;
            return joined(
                &member,
                Some(format!("Not on the network {} now.", member.ssid)),
            );
        };
        let now = Registered {
            addr,
            key,
            link: self.host.link_epoch(),
        };
        if self.registered.as_ref() == Some(&now) && self.registered_at.elapsed() < REFRESH {
            return joined(&member, None);
        }
        let _lock = match self.lock().await {
            Ok(lock) => lock,
            Err(why) => return joined(&member, Some(why)),
        };
        // Both were read before the lock: a removal, a new address of the ground
        // station or a new pairing key may have come in between.
        let stored = FleetMembership::load(&self.paths.membership);
        if stored.as_ref() != Some(&member) {
            let moved = stored.filter(|stored| {
                member
                    == FleetMembership {
                        gs_addr: member.gs_addr,
                        ..stored.clone()
                    }
            });
            if let Some(moved) = moved {
                // The next check asks at the new address.
                return joined(&moved, None);
            }
            self.forget();
            return None;
        }
        if !self.paired_on(&now.key) {
            return joined(&member, None);
        }
        let registered_key = files::read_key(&self.paths.key);
        let station = Station {
            addr: member.gs_addr,
            key: &member.gs_key,
        };
        let proof = Proof {
            api_key: &now.key,
            token: "",
            registered_key,
        };
        match self.ask(&station, now.addr, proof).await {
            Reply::Admitted(answer) => {
                member.slot = answer.slot;
                match self.complete(&member, answer.radio, now).await {
                    Ok(()) => joined(&member, None),
                    Err(why) => joined(&member, Some(why)),
                }
            }
            Reply::Refused(why) | Reply::Unsealed(why) => {
                Some(Standing::of_member(&member, JoinState::Refused, Some(why)))
            }
            Reply::Silent => joined(&member, Some(no_answer(member.gs_addr))),
        }
    }

    /// Drop what this process still meant to do for the fleet.
    fn forget(&mut self) {
        self.registered = None;
        self.given_radio = None;
        self.radio = None;
    }

    /// Forget the fleet. The saved network stays: it may be the operator's only
    /// way to the node.
    fn leave(&mut self) {
        tracing::info!("fleet_left_unpaired");
        self.forget();
        for path in [&self.paths.key, &self.paths.membership] {
            if let Err(e) = files::remove(path) {
                tracing::warn!(path = %path.display(), error = %e, "fleet_leave_remove_failed");
            }
        }
    }
}

/// Unix seconds now.
fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Join and stay joined for the life of the process. Drone profile only. The
/// radio key goes in through `bind`, which owns every change of it.
pub async fn run(
    run_dir: std::path::PathBuf,
    bind: Arc<BindOrchestrator>,
    mut shutdown: watch::Receiver<bool>,
) {
    let paths = JoinPaths::live();
    let control_sock = run_dir.join(Path::new(crate::role_persist::CONTROL_SOCK_NAME));
    let host = SystemHost::new(control_sock, bind);
    let mut joiner = Joiner::new(paths, host);
    joiner.take_boot_file();
    loop {
        joiner.step().await;
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = shutdown.changed() => return,
        }
    }
}
