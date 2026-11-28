//! Runtime paths of the LoRa lane. Run-dir files resolve under the
//! `ADOS_RUN_DIR` override through `ados_protocol::paths::run_dir`.

use std::path::PathBuf;

/// Schema version of both sidecars, kept equal to the `contracts.toml` rows.
pub const LORA_SIDECAR_VERSION: u16 = 1;

/// The lane state sidecar (`GET /api/v1/lora` minus `present`), honouring
/// `ADOS_RUN_DIR`.
pub fn lora_json() -> PathBuf {
    ados_protocol::paths::lora_json()
}

/// Beacons heard on the lane, newest first (`GET /api/v1/lora/beacons`),
/// honouring `ADOS_RUN_DIR`.
pub fn lora_beacons_json() -> PathBuf {
    ados_protocol::paths::lora_beacons_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_versions_match_the_registry() {
        assert_eq!(
            Some(LORA_SIDECAR_VERSION),
            ados_protocol::contracts::sidecar_version("lora")
        );
        assert_eq!(
            Some(LORA_SIDECAR_VERSION),
            ados_protocol::contracts::sidecar_version("lora-beacons")
        );
    }
}
