//! The `video.wfb` slice the WFB status base block seeds from
//! ([`ados_protocol::wfb_status::WfbStatusConfig`]).
//!
//! These are configured values, not measurements: an absent file, section or
//! key reads the schema default the radio itself runs at. A malformed config is
//! the caller's error to surface, never a base block that reports a channel or
//! power the radio is not configured for.

use std::path::Path;

use ados_protocol::wfb_status::WfbStatusConfig;

/// Load the `video.wfb` status slice from the config file at `path`.
pub fn load(path: &Path) -> Result<WfbStatusConfig, String> {
    crate::schema::load_slice(path, "/video/wfb")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_absent_file_section_or_key_reads_the_schema_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(&dir.path().join("nope.yaml")).unwrap().channel, 149);

        let cfg_path = dir.path().join("config.yaml");
        std::fs::write(&cfg_path, "agent:\n  name: x\n").unwrap();
        assert_eq!(load(&cfg_path).unwrap().channel, 149);

        std::fs::write(
            &cfg_path,
            "video:\n  wfb:\n    channel: 157\n    tx_power_dbm: 10\n",
        )
        .unwrap();
        let cfg = load(&cfg_path).unwrap();
        assert_eq!(cfg.channel, 157);
        assert_eq!(cfg.tx_power_dbm, json!(10));
        // An absent key is the schema default the radio runs at, not null.
        assert_eq!(cfg.topology, json!("host_vbus"));
        assert_eq!(cfg.tx_power_max_dbm, json!(15));
    }

    #[test]
    fn a_malformed_config_is_an_error_not_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.yaml");
        std::fs::write(&cfg_path, "video:\n  wfb:\n    channel: [nope\n").unwrap();
        assert!(load(&cfg_path).is_err());
        std::fs::write(&cfg_path, "video:\n  wfb:\n    channel: high\n").unwrap();
        assert!(load(&cfg_path).is_err());
    }
}
