//! An install's checked contents and the payloads it needs, both ready before
//! anything already installed is touched.

use super::*;

/// Archive contents past every check that needs no state lock: signature and
/// revocation, compatibility, the first-party gates and the service block.
#[derive(Debug)]
pub(crate) struct CheckedInstall {
    pub(super) contents: ArchiveContents,
    /// The verified signer, `None` when unsigned.
    pub(super) signer: Option<String>,
    pub(super) archive_sha256: Option<String>,
}

/// A checked install with every payload it needs on disk.
#[derive(Debug)]
pub(crate) struct PreparedInstall {
    pub(super) checked: CheckedInstall,
    pub(super) payloads: FetchedPayloads,
}

/// The payloads of one install, in a directory that is removed on drop.
#[derive(Debug)]
pub(super) struct FetchedPayloads {
    pub(super) dir: PathBuf,
    /// `(path, sha256)` per payload.
    pub(super) files: Vec<(String, String)>,
}

impl Drop for FetchedPayloads {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Downloads an install's payloads. Holds no controller, so a large download
/// never blocks another lifecycle call.
pub(crate) struct PayloadFetcher {
    pub(super) install_dir: PathBuf,
    pub(super) profile: String,
    /// `None` builds the live HTTPS client.
    pub(super) source: Option<Arc<dyn DownloadSource>>,
}

impl PayloadFetcher {
    /// Download every payload `checked` needs on this node.
    pub(crate) fn prepare(
        &self,
        checked: CheckedInstall,
    ) -> Result<PreparedInstall, LifecycleError> {
        let payloads = self.fetch(&checked.contents.manifest)?;
        Ok(PreparedInstall { checked, payloads })
    }

    /// Download every payload that applies to this node (its profile and
    /// `<arch>-<os>`), each streamed, capped at [`PAYLOAD_MAX_BYTES`], and
    /// checked against the pinned size and sha256.
    fn fetch(&self, manifest: &PluginManifest) -> Result<FetchedPayloads, LifecycleError> {
        let mut fetched = FetchedPayloads {
            dir: self.install_dir.join(format!(
                ".{}.payloads-{}-{}",
                manifest.id,
                std::process::id(),
                now_ms()
            )),
            files: Vec::new(),
        };
        let applicable = manifest.applicable_payloads(&self.profile, &host_arch_os());
        if applicable.is_empty() {
            return Ok(fetched);
        }
        // One budget for the whole install: what the payloads download, and
        // as much again for what an unpacked one inflates to (each unpack
        // checks its own declared size against the room left as well).
        let fetched_bytes: u64 = applicable.iter().map(|p| p.size_bytes).sum();
        let unpacked_bytes: u64 = applicable
            .iter()
            .filter(|p| p.unpack.is_some())
            .map(|p| p.size_bytes)
            .sum();
        let budget = fetched_bytes.saturating_add(unpacked_bytes);
        if budget > PAYLOADS_INSTALL_MAX_BYTES {
            return Err(SupervisorError(format!(
                "plugin {}: payloads total {budget} bytes; the per-install cap is \
                 {PAYLOADS_INSTALL_MAX_BYTES}",
                manifest.id
            ))
            .into());
        }
        std::fs::create_dir_all(&self.install_dir)?;
        crate::archive::check_room(&self.install_dir, budget, &manifest.id)
            .map_err(|e| SupervisorError(format!("plugin {}: {e}", manifest.id)))?;
        let source: Arc<dyn DownloadSource> = match &self.source {
            Some(s) => s.clone(),
            None => Arc::new(HttpDownloadSource::new()),
        };
        for payload in applicable {
            fetch_to_file(
                source.as_ref(),
                &payload.source,
                &fetched.dir.join(&payload.path),
                PAYLOAD_MAX_BYTES,
                Some(payload.size_bytes),
                &payload.sha256,
            )
            .map_err(|e| {
                SupervisorError(format!(
                    "plugin {}: payload {}: {e}",
                    manifest.id, payload.path
                ))
            })?;
            tracing::info!(
                plugin_id = %manifest.id,
                path = %payload.path,
                bytes = payload.size_bytes,
                "plugin_payload_fetched"
            );
            fetched
                .files
                .push((payload.path.clone(), payload.sha256.clone()));
        }
        Ok(fetched)
    }
}
