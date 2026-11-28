//! The signer keys this node trusts, as Mission Control reads them.

use super::PluginSupervisor;
use crate::signing::{load_trusted_keys, TrustedKey};

impl PluginSupervisor {
    /// Every enrolled signer key that is not revoked, sorted by signer id,
    /// each paired with whether it is a pinned first-party key. An unreadable
    /// revocation list is an error: it never re-trusts a revoked signer.
    pub fn trusted_signers(&self) -> Result<Vec<(TrustedKey, bool)>, String> {
        let revoked = self.revocations()?.signers;
        Ok(load_trusted_keys(Some(&self.trusted_keys_dir))
            .into_values()
            .filter(|key| !revoked.contains(&key.signer_id))
            .map(|key| {
                let first_party = self.is_first_party(Some(&key.signer_id));
                (key, first_party)
            })
            .collect())
    }
}
