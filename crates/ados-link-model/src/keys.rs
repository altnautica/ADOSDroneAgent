//! Where the link keys live, and the one rule for reading the shared bind key.

/// Persistent WFB key directory on Linux.
pub const WFB_KEY_DIR: &str = "/etc/ados/wfb";
/// The environment variable that relocates the WFB key directory.
pub const WFB_KEY_DIR_ENV: &str = "ADOS_WFB_KEY_DIR";
/// The canonical drone key shared with the ground station after bind (Linux).
pub const DRONE_KEY: &str = "/etc/drone.key";

/// The WFB key directory: `ADOS_WFB_KEY_DIR` when set and non-empty, else
/// [`WFB_KEY_DIR`] under the host's config root.
pub fn wfb_key_dir() -> std::path::PathBuf {
    std::env::var_os(WFB_KEY_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ados_protocol::paths::resolve(WFB_KEY_DIR))
}

/// The local TX keypair (present ⟺ this node is WFB-paired).
pub fn wfb_tx_key() -> std::path::PathBuf {
    wfb_key_dir().join("tx.key")
}

/// The local RX key (decrypts the peer's transmissions).
pub fn wfb_rx_key() -> std::path::PathBuf {
    wfb_key_dir().join("rx.key")
}

/// The shared bind key: [`DRONE_KEY`] on Linux, `drone.key` under the host's
/// config root elsewhere.
pub fn drone_key() -> std::path::PathBuf {
    if cfg!(target_os = "linux") {
        std::path::PathBuf::from(DRONE_KEY)
    } else {
        ados_protocol::paths::etc_dir().join("drone.key")
    }
}

/// The wfb-ng key file size. A shared-key file of any other length is not a key.
pub const DRONE_KEY_BYTES: usize = 64;

/// What reading the shared bind key found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedKey {
    /// A whole key: the node is bound.
    Bound([u8; DRONE_KEY_BYTES]),
    /// No key file: the node has not been bound yet, and the planes that derive
    /// a key from it run on their published cold-start constant until it is.
    Absent,
    /// A key file exists but could not be read, or is not exactly
    /// [`DRONE_KEY_BYTES`] long (a half-written rewrite, a permissions fault).
    /// This is NOT the unbound case: falling back to the cold-start constant
    /// here would quietly downgrade a bound node to a key anyone can compute.
    Unavailable(String),
}

/// Read the shared key the bind protocol delivers byte-for-byte to both rigs.
///
/// Every plane that derives a symmetric key from the shared file (the presence
/// beacon, the hop announce, the swarm bus) reads it through here so they agree
/// on the rule: only a missing file means "unbound"; any other failure is
/// [`SharedKey::Unavailable`] and the caller must refuse to authenticate rather
/// than fall back.
pub fn load_shared_key_at(path: &std::path::Path) -> SharedKey {
    match std::fs::read(path) {
        Ok(bytes) => match <[u8; DRONE_KEY_BYTES]>::try_from(bytes.as_slice()) {
            Ok(key) => SharedKey::Bound(key),
            Err(_) => SharedKey::Unavailable(format!(
                "{} is {} bytes, expected {DRONE_KEY_BYTES}",
                path.display(),
                bytes.len()
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SharedKey::Absent,
        Err(e) => SharedKey::Unavailable(format!("{}: {e}", path.display())),
    }
}

/// [`load_shared_key_at`] on the canonical [`drone_key`] path.
pub fn load_shared_key() -> SharedKey {
    load_shared_key_at(&drone_key())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_key_file_reads_as_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drone.key");
        assert_eq!(load_shared_key_at(&path), SharedKey::Absent);
        std::fs::write(&path, [7u8; DRONE_KEY_BYTES]).unwrap();
        assert_eq!(
            load_shared_key_at(&path),
            SharedKey::Bound([7u8; DRONE_KEY_BYTES])
        );
        // A half-written rewrite is not the unbound state.
        std::fs::write(&path, [7u8; 10]).unwrap();
        assert!(matches!(
            load_shared_key_at(&path),
            SharedKey::Unavailable(_)
        ));
        // Nor is a path that cannot be read as a file.
        assert!(matches!(
            load_shared_key_at(dir.path()),
            SharedKey::Unavailable(_)
        ));
    }
}
