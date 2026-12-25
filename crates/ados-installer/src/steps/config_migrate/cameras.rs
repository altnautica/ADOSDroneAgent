//! The install-time move of the retired `video.cameras` and `vision.cameras`
//! lists into the top-level `cameras[]` list.
//!
//! The rewrite itself is [`migrate_legacy_camera_lists`];
//! this applies it to the file through the shared config writer. It runs here, once
//! per install or upgrade, and never from a service's startup path: the
//! services read only the top-level list.

use std::path::Path;

use ados_config::cameras::migrate_legacy_camera_lists;
use ados_config::store::update_config;
use serde_norway::Value as Yaml;

/// Migrate the camera lists of the config at `config`, through the shared config
/// writer. `Ok(true)` when the file changed; an absent config is left alone and
/// an unparseable one is an error.
pub fn apply(config: &Path) -> Result<bool, String> {
    if !config.is_file() {
        return Ok(false);
    }
    let write = update_config(config, |root| {
        let mut doc = Yaml::Mapping(std::mem::take(root));
        migrate_legacy_camera_lists(&mut doc);
        if let Yaml::Mapping(migrated) = doc {
            *root = migrated;
        }
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    if write.wrote {
        tracing::info!("moved the camera lists to the top-level cameras list");
    }
    Ok(write.wrote)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: &str = "agent:\n  profile: drone\nvideo:\n  cameras:\n    - id: main\n      source: /dev/video0\nvision:\n  cameras:\n    - id: main\n      kind: capture\n";

    #[test]
    fn the_file_is_rewritten_once_and_then_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, LEGACY).unwrap();
        assert_eq!(apply(&config), Ok(true));
        let doc: serde_norway::Value =
            serde_norway::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let want: serde_norway::Value = serde_norway::from_str(
            "agent:\n  profile: drone\nvideo: {}\nvision: {}\ncameras:\n  - id: main\n    source: /dev/video0\n    capture: true\n",
        )
        .unwrap();
        assert_eq!(doc, want);
        let before = std::fs::read_to_string(&config).unwrap();
        assert_eq!(apply(&config), Ok(false));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }

    #[test]
    fn an_absent_config_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("missing.yaml");
        assert_eq!(apply(&config), Ok(false));
    }

    #[test]
    fn an_unparseable_config_is_reported_and_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, "video: [unclosed\n").unwrap();
        assert!(apply(&config).is_err());
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "video: [unclosed\n"
        );
    }
}
