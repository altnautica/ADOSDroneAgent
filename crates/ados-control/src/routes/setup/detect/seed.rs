//! The boot-time profile: on a node set to `agent.profile: auto` whose
//! profile.conf names none, detect one and record it, so every service and the
//! heartbeat report what the hardware is.

use std::path::Path;
use std::time::Duration;

use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_protocol::sidecar::write_atomic;
use serde_norway::{Mapping, Value as Yaml};

use super::{detect, Detection};
use crate::routes::setup::model::{DetectSource, WizardProfile};
use crate::routes::setup::Config;

/// Buses answer unreliably while the units are still starting.
const SETTLE: Duration = Duration::from_secs(5);

/// Between attempts while the hardware does not say: something attached later
/// still settles it.
const RETRY: Duration = Duration::from_secs(30);

/// Detect and record the profile, if this node has none. Returns once one is
/// recorded, by this or by the operator. An explicit profile is never replaced
/// by a guess.
pub async fn seed_profile(state: AppState) {
    let config = state.paths.config.clone();
    let explicit = offload(move || Config::read(&config).text("/agent/profile").to_string())
        .await
        .unwrap_or_default();
    if !matches!(explicit.as_str(), "" | "auto") {
        return;
    }
    tokio::time::sleep(SETTLE).await;
    let conf = state.pairing_paths.profile_conf.clone();
    let mut said = "";
    while ados_config::read_profile_conf_value(&conf).is_none() {
        let detection = detect(&state).await;
        let Err(reason) = record(&conf, &detection) else {
            let profile = detection.profile.as_str();
            tracing::info!(profile, source = ?detection.source, "profile recorded");
            return;
        };
        if reason != said {
            tracing::warn!(reason, "node profile not settled yet");
            said = reason;
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// Record a detection the hardware settled.
fn record(conf: &Path, detection: &Detection) -> Result<(), &'static str> {
    if detection.source == DetectSource::Default {
        return Err("the hardware probes are tied");
    }
    if write_profile(conf, detection.profile) {
        Ok(())
    } else {
        Err("the detected profile could not be recorded")
    }
}

/// Set `profile` in profile.conf when the file names no known one; whether it
/// says `profile` afterwards. The installer keeps the release channel and
/// version in the same file, so every other key stays and a file that does not
/// parse is left alone.
fn write_profile(conf: &Path, profile: WizardProfile) -> bool {
    let mut document = match std::fs::read_to_string(conf) {
        Ok(text) => match serde_norway::from_str::<Yaml>(&text) {
            Ok(Yaml::Mapping(m)) => m,
            Ok(_) => Mapping::new(),
            Err(_) => return false,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Mapping::new(),
        Err(_) => return false,
    };
    let named = document
        .get("profile")
        .and_then(Yaml::as_str)
        .map(|p| p.replace('-', "_"));
    if let Some(named) = named {
        if ados_protocol::contracts::PROFILES.contains(&named.as_str()) {
            return named == profile.as_str();
        }
    }
    document.insert("profile".into(), profile.as_str().into());
    let Ok(body) = serde_norway::to_string(&document) else {
        return false;
    };
    let write = || {
        if let Some(dir) = conf.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_atomic(conf, body.as_bytes(), 0o644)
    };
    write()
        .inspect_err(|error| tracing::error!(%error, "profile.conf not written"))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conf(body: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.conf");
        if let Some(body) = body {
            std::fs::write(&path, body).unwrap();
        }
        (dir, path)
    }

    #[test]
    fn a_gap_is_filled_and_the_installers_keys_stay() {
        let (_dir, path) = conf(Some("channel: edge\nversion: 1.2.3\n"));
        assert!(write_profile(&path, WizardProfile::Visor));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("channel: edge") && text.contains("version: 1.2.3"));
        let recorded = ados_config::read_profile_conf_value(&path);
        assert_eq!(recorded.as_deref(), Some("visor"));
        let (_dir, absent) = conf(None);
        assert!(write_profile(&absent, WizardProfile::GroundStation));
    }

    #[test]
    fn a_profile_already_chosen_is_never_replaced() {
        let (_dir, path) = conf(Some("profile: workstation\n"));
        assert!(!write_profile(&path, WizardProfile::Drone));
        let (_dir, same) = conf(Some("profile: ground-station\n"));
        assert!(write_profile(&same, WizardProfile::GroundStation));
        assert!(std::fs::read_to_string(&same)
            .unwrap()
            .contains("ground-station"));
        let body = "profile: [unclosed\n";
        let (_dir, broken) = conf(Some(body));
        assert!(!write_profile(&broken, WizardProfile::Drone));
        assert_eq!(std::fs::read_to_string(&broken).unwrap(), body);
    }

    #[test]
    fn a_tie_records_nothing() {
        let (_dir, path) = conf(None);
        let mut detection = Detection {
            profile: WizardProfile::Drone,
            source: DetectSource::Default,
            ground_score: 0,
            air_score: 0,
            visor_score: 0,
            signals: Default::default(),
            detected_at: None,
        };
        assert!(record(&path, &detection).is_err());
        assert!(!path.exists());
        detection.source = DetectSource::Tiebreaker;
        assert!(record(&path, &detection).is_ok());
        assert!(path.exists());
    }
}
