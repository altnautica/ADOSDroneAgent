//! The ground station's fleet slot registry: which drone owns which
//! `fleet_slot`, persisted across restarts.
//!
//! A slot is the 8 low bits of a wfb-ng `link_id` (see
//! [`ados_link_model::config::link_id`]), so it is the addressing primitive the whole
//! N-drone transport rests on. Two drones sharing a slot share a `channel_id`,
//! and the wfb-ng `Aggregator` re-inits its FEC decoder on every foreign session
//! packet — session packets re-announce at ~1 Hz, so a duplicate slot thrashes
//! both drones' decoders about once a second and presents as unexplained link
//! loss. Slots are therefore ISSUED here, centrally, at pair time; they are
//! never negotiated between drones at runtime.
//!
//! [`FleetRegistry::allocate`] is idempotent by device id: re-pairing a drone
//! that already holds a slot returns the SAME slot rather than renumbering it.
//! Renumbering a flying drone would silently retune its transmitters mid-air.
//!
//! A removed drone that has not confirmed it dropped the fleet's radio key still
//! answers on its slot, so that slot is reserved rather than reissued (see
//! [`Removed`]).
//!
//! Persisted at [`FLEET_REGISTRY_PATH`] with the temp-file-plus-rename write the
//! router's `ParamCache::save` uses, so a crash mid-write can never leave a
//! truncated registry — the worst case is the previous complete generation.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use ados_link_model::config::FIRST_GROUP;
/// The registry's capacity: slots `1..=FLEET_MAX_SLOTS` are issuable. Re-exported
/// from the radio crate (which owns the `link_id` layout the bound comes from) so
/// a caller holding a `FleetRegistry` can name its limit without also depending
/// on `ados-radio`.
pub use ados_link_model::config::FLEET_MAX_SLOTS;
use ados_link_model::encoder::VideoTier;

/// Canonical on-disk location of the fleet registry.
pub const FLEET_REGISTRY_PATH: &str = "/var/lib/ados/fleet.json";

/// How often a running service re-reads this registry to pick up a slot issued
/// after it started. A drone can be paired long after a service is up, because
/// the pair route deliberately skips re-installing the receive unit when the
/// fleet key is unchanged, so every consumer of the registry needs the same
/// cadence rather than its own.
pub const FLEET_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

mod lan;
mod reserved;
pub use lan::LanLink;
pub use reserved::Removed;

/// One registered drone: its issued slot, the device it was issued to, and when.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FleetSlot {
    pub slot: u8,
    pub device_id: String,
    /// When the slot was issued, as INTEGER unix milliseconds.
    ///
    /// Integer ms, not fractional seconds, because this value is persisted as
    /// JSON and compared for equality. `SystemTime::as_secs_f64()` at a present-day
    /// epoch (~1.79e9) has an f64 ULP of about 2.4e-7, so a nanosecond-derived
    /// timestamp is not representable and does not reliably survive a JSON
    /// round-trip: it lost 1 ULP intermittently, which made
    /// `FleetRegistry`'s own `PartialEq` unreliable after `persist` + `load`.
    /// Integer ms is exact in both f64 and JSON out to the year 285000, so
    /// exactness is structural here rather than a convention a later edit can
    /// quietly break. Millisecond resolution is far more than a pair timestamp
    /// needs.
    pub paired_at_ms: u64,
    /// The per-pair relay secret, hex-encoded, or `None` for a registration
    /// made before this field existed.
    ///
    /// Per PAIR, not per fleet. Every member holds the shared radio keypair —
    /// that is what makes them a member — so a credential derived from it
    /// proves only that the caller is on the radio, which being on the radio
    /// already proved. This is the material that lets a drone tell its own
    /// ground station from anything else that can reach the air, including
    /// another drone in the same fleet.
    ///
    /// Optional so an existing registry loads unchanged; a registration
    /// without one is issued a secret the next time it is allocated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_secret: Option<String>,
    /// What the operator calls it; its device id stands in until it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// How to reach it over the hotspot, for a drone that joined one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan: Option<LanLink>,
    /// The digest of the pairing key it last registered over the hotspot, which
    /// recognises that drone when it registers again. Apart from `lan`, because
    /// a drone whose address went to another one still has to be recognised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_digest: Option<String>,
    /// The radio group it is on; `None` is the first one, where every drone
    /// pairs. Changed only once the ground station heard it on another group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The video tier the operator fixed for it; `None` leaves it to the ground
    /// station.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<VideoTier>,
    /// Set once the drone was removed without confirming it: it is no member any
    /// more, and its slot is held back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<Removed>,
}

impl FleetSlot {
    /// The id of the radio group it is on.
    pub fn group_id(&self) -> &str {
        self.group.as_deref().unwrap_or(FIRST_GROUP)
    }

    /// Whether it joined over the operator's router instead of this station's
    /// own hotspot.
    pub fn via_router(&self) -> bool {
        let addr = self.lan.as_ref().map(|lan| lan.addr);
        addr.is_some_and(|addr| !ados_protocol::pairing_posture::is_hotspot_addr(addr))
    }
}

/// The slot table, keyed by slot so iteration is always in slot order (the
/// order the receive-chain reconciler spawns instances in, and the order the
/// pair-status route renders).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FleetRegistry {
    by_slot: BTreeMap<u8, FleetSlot>,
}

/// The shortest device id a slot is issued to.
pub const DEVICE_ID_MIN_LEN: usize = 8;

/// Whether `id` can name an aircraft in the registry: 8 to
/// [`ados_protocol::node_status::MAX_DEVICE_ID`] bytes of ASCII letters,
/// digits, `-`, `_` or `.`, with no surrounding whitespace.
///
/// A one-character or blank id would otherwise be stored as given, and every
/// lookup that compares ids would have to guess what it meant.
pub fn is_valid_device_id(id: &str) -> bool {
    (DEVICE_ID_MIN_LEN..=ados_protocol::node_status::MAX_DEVICE_ID).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl FleetRegistry {
    /// Read the registry from `path`. A missing file is an empty fleet (the
    /// pre-first-pair state).
    ///
    /// An unparseable one also starts empty — a corrupt registry must not wedge
    /// the ground station into refusing every pair — but it is QUARANTINED
    /// first, because starting empty alone was quietly destructive. The next
    /// successful [`persist`](Self::persist) rewrites the file, so every other
    /// drone's slot assignment was gone and those slots were free to be issued
    /// again to different devices. Two drones on one slot share a `channel_id`
    /// and thrash each other's FEC decoder, which is the precise failure the
    /// slot registry exists to prevent, and it would have arrived with only a
    /// warning in the log to explain it.
    ///
    /// Moving the file aside keeps the assignments recoverable by hand and
    /// leaves evidence that outlives the log.
    pub fn load(path: &Path) -> Self {
        let Ok(body) = std::fs::read(path) else {
            return Self::default();
        };
        match serde_json::from_slice::<Self>(&body) {
            Ok(reg) => reg,
            Err(e) => {
                let quarantined = quarantine(path);
                tracing::error!(
                    path = %path.display(),
                    error = %e,
                    quarantined = quarantined.as_deref().unwrap_or("FAILED"),
                    "fleet_registry_unparseable_quarantined_starting_empty"
                );
                Self::default()
            }
        }
    }

    /// Issue `device_id` a slot, or return the one it already holds.
    ///
    /// Idempotent by device id: a re-pair never renumbers a drone that may be
    /// airborne, and a removed drone whose slot is reserved takes that one back.
    /// A fresh device takes the LOWEST free slot in `1..=FLEET_MAX_SLOTS`, so a
    /// released slot is reused before the table grows; a reserved one is not
    /// free. `None` when all [`FLEET_MAX_SLOTS`] slots are taken or reserved —
    /// the caller surfaces that as `E_FLEET_FULL` rather than evicting a
    /// registered drone ([`full_message`](Self::full_message) says which).
    ///
    /// `paired_at_ms` on an existing entry is left alone: the field records when
    /// the slot was first issued, which is what makes a re-pair observably
    /// idempotent rather than looking like a new registration.
    pub fn allocate(&mut self, device_id: &str) -> Option<u8> {
        if let Some(entry) = self.entry_of_any(device_id) {
            entry.removed = None;
            return Some(entry.slot);
        }
        let slot = (1..=FLEET_MAX_SLOTS).find(|s| !self.by_slot.contains_key(s))?;
        self.by_slot.insert(
            slot,
            FleetSlot {
                slot,
                device_id: device_id.to_string(),
                paired_at_ms: now_unix_ms(),
                relay_secret: generate_relay_secret_opt(),
                ..Default::default()
            },
        );
        Some(slot)
    }

    /// Drop `device_id`'s registration, freeing its slot for the next
    /// allocation. `true` when a registration was removed. Only for a drone that
    /// no longer holds the fleet's radio key or never got it; any other one is
    /// [`reserve`](Self::reserve)d.
    pub fn release(&mut self, device_id: &str) -> bool {
        let Some(slot) = self.slot_of(device_id) else {
            return false;
        };
        self.by_slot.remove(&slot).is_some()
    }

    /// The slot `device_id` holds, if it is registered. Exact match only: a node
    /// has one device id (`ados_protocol::identity`), so an id that merely shares
    /// a prefix with a registered one is a different aircraft.
    pub fn slot_of(&self, device_id: &str) -> Option<u8> {
        let needle = device_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.slots().find(|s| s.device_id == needle).map(|s| s.slot)
    }

    /// The registration `device_id` holds, for a change to its name or its
    /// hotspot link. Exact match only, as [`slot_of`](Self::slot_of).
    pub fn entry_mut(&mut self, device_id: &str) -> Option<&mut FleetSlot> {
        let slot = self.slot_of(device_id)?;
        self.by_slot.get_mut(&slot)
    }

    /// Put `device_id` on radio group `group`. Whether it is registered.
    pub fn set_group(&mut self, device_id: &str, group: &str) -> bool {
        let Some(entry) = self.entry_mut(device_id) else {
            return false;
        };
        entry.group = (group != FIRST_GROUP).then(|| group.to_owned());
        true
    }

    /// Every registered slot, in ascending slot order. A reserved slot has no
    /// registered drone and is not among them.
    pub fn slots(&self) -> impl Iterator<Item = &FleetSlot> {
        self.by_slot.values().filter(|s| s.removed.is_none())
    }

    /// True when no drone is registered (the pre-first-pair state).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of registered drones.
    pub fn len(&self) -> usize {
        self.slots().count()
    }

    /// Write the registry to `path` atomically, creating the parent directory if
    /// needed. Blocking disk I/O — call from a
    /// synchronous context, never directly on the reactor.
    ///
    /// 0600, like every other file this agent writes that describes who is
    /// paired with whom.
    pub fn persist(&self, path: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        ados_protocol::sidecar::write_atomic(path, &body, 0o600)
    }
}

/// Move an unparseable registry aside, returning where it went.
///
/// Never clobbers an earlier quarantine: repeated corruption is exactly when
/// the OLDEST copy is the one most likely to still hold the real assignments,
/// so a suffix is added until a free name is found. Best-effort — a failure
/// here must not stop the ground station coming up, and the caller reports it.
fn quarantine(path: &Path) -> Option<String> {
    for n in 0..100 {
        let candidate = if n == 0 {
            path.with_extension("json.corrupt")
        } else {
            path.with_extension(format!("json.corrupt.{n}"))
        };
        if candidate.exists() {
            continue;
        }
        return match std::fs::rename(path, &candidate) {
            Ok(()) => Some(candidate.display().to_string()),
            Err(_) => None,
        };
    }
    None
}

/// A fresh per-pair relay secret, hex-encoded.
///
/// Fails closed: if the OS cannot give us randomness we return `None` rather
/// than a predictable value, and the pairing proceeds without a secret. A
/// missing secret degrades to today's behaviour — the relay presents nothing —
/// which is honest. A guessable one would look like a credential and not be
/// one, which is worse than having none.
fn generate_relay_secret_opt() -> Option<String> {
    let mut secret = [0u8; ados_protocol::relay_ticket::RELAY_SECRET_LEN];
    getrandom::fill(&mut secret).ok()?;
    Some(secret.iter().map(|b| format!("{b:02x}")).collect())
}

/// Wall clock as integer unix milliseconds. See [`FleetSlot::paired_at_ms`] for
/// why this is not fractional seconds.
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
