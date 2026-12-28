//! Writing down what the ground station answered.

use ados_control_core::pairing_store::{self, PairingDoc, WriterLock};
use ados_link_model::config::{FIRST_DRONE_SLOT, FLEET_MAX_SLOTS};
use ados_protocol::fleet_join::{FleetMembership, JoinRadio};
use tokio::time::Instant;

use super::{files, unix_now, GivenRadio, JoinHost, Joiner, Registered};

impl<H: JoinHost> Joiner<H> {
    /// Take the lock every writer of the pairing takes, which a removal by the
    /// ground station waits for.
    pub(super) async fn lock(&self) -> Result<WriterLock, String> {
        pairing_store::lock_writers(&self.paths.pairing)
            .await
            .map_err(|e| format!("The pairing state is busy: {e}"))
    }

    /// Whether the node is paired on `key` now.
    pub(super) fn paired_on(&self, key: &str) -> bool {
        PairingDoc::read(&self.paths.pairing)
            .is_ok_and(|doc| doc.paired && doc.api_key.as_deref() == Some(key))
    }

    /// Record an admission (see the module docs for the order). The caller holds
    /// [`Self::lock`], since before it asked.
    pub(super) async fn complete(
        &mut self,
        member: &FleetMembership,
        radio: Option<JoinRadio>,
        told: Registered,
    ) -> Result<(), String> {
        if !(FIRST_DRONE_SLOT..=FLEET_MAX_SLOTS).contains(&member.slot) {
            return Err(format!(
                "The ground station issued slot {}, which no drone can fly on.",
                member.slot
            ));
        }
        self.pair(&member.gs_device_id, &told.key)?;
        files::store_key(&self.paths.key, &told.key)?;
        let radio_elsewhere = radio.is_none() && self.radio_of_another(&member.gs_device_id)?;
        // Before the slot: the install records the slot with the key, so the
        // radio starts on both at once.
        self.given_radio = radio.map(|radio| GivenRadio {
            gs_device_id: member.gs_device_id.clone(),
            slot: member.slot,
            radio,
        });
        self.install_radio().await;
        // The slot is the radio's address. On another station's fleet it is that
        // station's to give.
        if !radio_elsewhere {
            self.take_slot(member.slot).await?;
            self.follow_slot().await?;
        }
        member
            .store(&self.paths.membership)
            .map_err(|e| format!("The fleet membership could not be saved: {e}"))?;
        files::remove(&self.paths.pending)
            .map_err(|e| format!("The used join file could not be removed: {e}"))?;
        self.registered = Some(told);
        self.registered_at = Instant::now();
        Ok(())
    }

    /// Install a radio setup that could not go in with its join, unless the
    /// drone has left that fleet since.
    pub(super) async fn install_waiting_radio(&mut self) {
        let Some(from) = self.given_radio.as_ref().map(|g| g.gs_device_id.clone()) else {
            return;
        };
        let Ok(_lock) = self.lock().await else {
            return;
        };
        // A join that failed half way has no membership yet, and gives the setup
        // again when it is repeated.
        let member = FleetMembership::load(&self.paths.membership);
        if member.is_some_and(|m| m.gs_device_id == from) {
            self.install_radio().await;
        } else {
            self.given_radio = None;
        }
    }

    /// Install the radio setup the ground station gave, when there is one and
    /// it may happen now. It does not hold up the join, which works without it.
    pub(super) async fn install_radio(&mut self) {
        if let Some(given) = &self.given_radio {
            if self
                .host
                .install_radio(&given.gs_device_id, given.slot, &given.radio)
                .await
            {
                self.given_radio = None;
            }
        }
    }

    /// Pair the node on `key` when it is not already.
    fn pair(&self, owner: &str, key: &str) -> Result<(), String> {
        let failed = |e: String| format!("The pairing could not be saved: {e}");
        PairingDoc::read(&self.paths.pairing).map_err(failed)?;
        if self.paired_on(key) {
            return Ok(());
        }
        pairing_store::pair_with(&self.paths.pairing, owner, key, unix_now())
            .map_err(|e| failed(e.to_string()))
    }

    /// Whether the long-range radio is paired to a ground station other than
    /// `gs_device_id`.
    fn radio_of_another(&self, gs_device_id: &str) -> Result<bool, String> {
        let config = ados_config::schema::read_document(&self.paths.config)?;
        let paired_with = config
            .as_ref()
            .and_then(|doc| doc.pointer("/video/wfb/paired_with_device_id"))
            .and_then(serde_json::Value::as_str);
        Ok(paired_with.is_some_and(|with| !with.is_empty() && with != gs_device_id))
    }

    /// Put the issued slot in the config, where the radio follows it. The config
    /// writer restarts what has to restart.
    async fn take_slot(&self, slot: u8) -> Result<(), String> {
        if ados_config::fleet_slot::local_slot_from(&self.paths.config) == Ok(Some(slot)) {
            return Ok(());
        }
        self.host
            .write_config("video.wfb.fleet_slot", slot.into())
            .await
            .map_err(|e| format!("The fleet slot could not be saved: {e}"))
    }

    /// Let the autopilot's system id follow the slot, unless the operator decided
    /// about that already: the ground station tells its drones apart by it.
    async fn follow_slot(&self) -> Result<(), String> {
        let failed = |e| format!("The slot's system id could not be turned on: {e}");
        let decided = ados_config::schema::read_document(&self.paths.config)
            .map_err(failed)?
            .is_some_and(|doc| doc.pointer("/mavlink/adopt_slot_system_id").is_some());
        if decided {
            return Ok(());
        }
        self.host
            .write_config("mavlink.adopt_slot_system_id", true.into())
            .await
            .map_err(failed)
    }
}
