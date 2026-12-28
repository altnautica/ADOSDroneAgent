//! The network's passphrase: where it comes from and how it changes.

use super::*;

impl HostapdManager {
    /// Resolve the AP passphrase. `/etc/ados/ap-passphrase` is its only source:
    /// the join file, the displays and the console all read it. Until it exists
    /// it is filled from the configured `network.hotspot.password`, else with a
    /// freshly GENERATED per-unit value.
    ///
    /// The last step used to be a single built-in string shared by every unit
    /// ever shipped. One published default on every access point is not a
    /// secret; anyone within radio range of any ADOS ground station could join
    /// the network of any other.
    ///
    /// Generating instead is only safe because the value is now displayed —
    /// on the installer's completion summary, in the on-box status view, and
    /// through the console. If that display path is ever removed, this must go
    /// back with it.
    ///
    /// Read again on every pass, so a passphrase the installer or a join file
    /// was minted from and the one on the air are always the same.
    pub(super) fn ensure_passphrase(&mut self) {
        let path = self.paths.passphrase.clone();
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        if !on_disk.trim().is_empty() {
            // Written by hand with a space too many: every reader has to see
            // what is on the air.
            if on_disk != format!("{}\n", on_disk.trim()) {
                self.keep_passphrase(on_disk.trim());
            }
            self.adopt_passphrase(on_disk.trim(), "file");
            return;
        }
        let configured = self.config.settings.password.trim().to_string();
        if !configured.is_empty() {
            self.keep_passphrase(&configured);
            self.adopt_passphrase(&configured, "config");
            return;
        }
        if !self.passphrase.is_empty() {
            // Generated earlier and not persisted; a new one every pass would
            // cut every client off.
            return;
        }
        let fresh = match ados_protocol::secret_gen::generate_ap_passphrase() {
            Ok(fresh) => fresh,
            Err(e) => {
                // No passphrase, no network: an empty one renders no config. A
                // missing access point is visible and recoverable; one on a
                // guessable key is neither.
                error!(error = %e, "ap_passphrase_generate_failed_refusing_to_start_ap");
                return;
            }
        };
        // Create EXCLUSIVELY, and adopt the winner on a collision, so every
        // process that resolves the passphrase on a fresh boot ends up on the
        // value hostapd actually loads.
        match create_new_private(&path, format!("{fresh}\n").as_bytes()) {
            Ok(()) => self.adopt_passphrase(&fresh, "generated"),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let winner = std::fs::read_to_string(&path).unwrap_or_default();
                match winner.trim() {
                    "" => {
                        warn!("ap_passphrase_race_left_an_unreadable_file");
                        self.adopt_passphrase(&fresh, "generated");
                    }
                    other => self.adopt_passphrase(other, "concurrent_writer"),
                }
            }
            Err(e) => {
                error!(
                    error = %e,
                    path = %path.display(),
                    "ap_passphrase_generated_but_not_persisted"
                );
                self.adopt_passphrase(&fresh, "generated");
            }
        }
    }

    /// Write a usable `value` to the file. A failure is logged and tried again on
    /// the next pass; the hotspot runs on the value meanwhile.
    fn keep_passphrase(&self, value: &str) {
        if validate_ap_settings(None, Some(value), None).is_ok() {
            let _ = write_with_mode(&self.paths.passphrase, &format!("{value}\n"), 0o600);
        }
    }

    fn adopt_passphrase(&mut self, value: &str, source: &'static str) {
        if self.passphrase != value {
            info!(source, "ap_passphrase_loaded");
            self.passphrase = value.to_string();
        }
    }

    /// Replace the passphrase, on disk and from the next pass on the air.
    pub fn set_passphrase(&mut self, value: &str) -> Result<(), String> {
        validate_ap_settings(None, Some(value), None)?;
        write_with_mode(&self.paths.passphrase, &format!("{value}\n"), 0o600)
            .map_err(|e| format!("the passphrase could not be saved: {e}"))?;
        self.passphrase = value.to_string();
        Ok(())
    }
}

/// Create `path` with `body`, readable by its owner only, failing if it already
/// exists.
///
/// `O_EXCL` is the point: it makes concurrent first-boot generation safe
/// without having to order the processes that do it.
fn create_new_private(path: &std::path::Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(body)?;
    f.sync_all()
}
