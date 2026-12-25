//! `POST /api/v1/setup/profile`: the operator's choice of what this node is,
//! and `/redetect`: ask the hardware again.
//!
//! A change of profile is more than a restart: the old profile's units have to
//! be stopped and disabled and the new one's enabled, with the supervisor down
//! meanwhile. That sequence stops this process and writes unit links its
//! sandbox cannot, so it runs as a transient unit of its own
//! (`ados-supervisor switch-profile`).

use std::path::Path;
use std::time::Duration;

use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_proc::run::{run, RunOutcome};
use axum::extract::State;
use axum::Json;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use super::detect;
use super::model::{GroundRole, ProfileSuggestion, SetupActionResult, WizardProfile};
use super::{status, Config};
use crate::routes::config_rw::{write_leaves, Leaf};

const SUPERVISOR: &str = "/opt/ados/bin/ados-supervisor";
const SWITCH_UNIT: &str = "ados-profile-switch";

pub(super) const PROFILE: &str = "agent.profile";
pub(super) const ROLE: &str = "ground_station.role";
/// Follows the profile: only a ground station has several MAVLink injectors to
/// arbitrate between.
pub(super) const ARBITRATION: &str = "mavlink.injector_arbitration";

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ProfileChoiceRequest {
    pub profile: WizardProfile,
    /// The receive role of a ground station; `direct` when absent.
    #[serde(default)]
    pub ground_role: Option<GroundRole>,
    /// Apply a change to the running node at once.
    #[serde(default)]
    pub auto_restart: bool,
}

/// What a profile change needs before the running node follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pending {
    /// The unit set changes.
    Switch,
    /// Only the role does.
    Restart,
}

/// `POST /api/v1/setup/profile`.
pub async fn configure(
    State(state): State<AppState>,
    Json(request): Json<ProfileChoiceRequest>,
) -> Json<SetupActionResult> {
    let (mut result, pending) = choose(&state, &request).await;
    if request.auto_restart {
        if let Some(pending) = pending {
            dispatch(pending, &mut result).await;
        }
    }
    Json(result)
}

/// `POST /api/v1/setup/profile/redetect`: probe now and replace the stored
/// detection.
pub async fn redetect(State(state): State<AppState>) -> Json<ProfileSuggestion> {
    let found = detect::detect(&state).await;
    let path = state.paths.config.clone();
    let config = offload(move || Config::read(&path))
        .await
        .unwrap_or(Config(Value::Null));
    Json(status::suggestion(&config, found))
}

/// The leaves a choice changes, and what the running node then needs.
fn plan(
    config: &Config,
    running: &str,
    request: &ProfileChoiceRequest,
) -> (Vec<Leaf>, Option<Pending>) {
    let profile = request.profile.as_str();
    let ground = request.profile == WizardProfile::GroundStation;
    let role = request.ground_role.unwrap_or(GroundRole::Direct).as_str();
    let mut leaves: Vec<Leaf> = Vec::new();
    if config.text("/agent/profile") != profile {
        leaves.push((PROFILE, Some(json!(profile))));
    }
    let new_role = ground && config.text("/ground_station/role") != role;
    if new_role {
        leaves.push((ROLE, Some(json!(role))));
    }
    // A drone with arbitration on is refused by the config, so a `true` a
    // ground station left goes with the switch. A ground station that stays one
    // keeps what the operator set.
    let arbitrates = config.on("/mavlink/injector_arbitration");
    if !ground && arbitrates {
        leaves.push((ARBITRATION, None));
    } else if ground && running != profile && !arbitrates {
        leaves.push((ARBITRATION, Some(json!(true))));
    }
    let pending = if running != profile {
        Some(Pending::Switch)
    } else {
        new_role.then_some(Pending::Restart)
    };
    (leaves, pending)
}

/// A warning when a first choice contradicts the node's name. Later ones are
/// deliberate.
fn name_advisory(previous: &str, hostname: &str, chosen: WizardProfile) -> Option<Value> {
    let suggested = detect::suggested_by_hostname(hostname).filter(|s| *s != chosen)?;
    if !matches!(previous, "" | "auto") {
        return None;
    }
    let (suggested, chosen) = (suggested.as_str(), chosen.as_str());
    Some(json!({
        "code": "profile_hostname_mismatch",
        "hostname": hostname,
        "hostname_suggests": suggested,
        "chosen": chosen,
        "message": format!(
            "Hostname '{hostname}' suggests profile '{suggested}', but you picked '{chosen}'. \
             Confirm this is intentional."
        ),
    }))
}

/// Store the choice. What the running node still needs is returned, for the
/// caller to [`dispatch`]: a batch does so only once every section is in.
pub(super) async fn choose(
    state: &AppState,
    request: &ProfileChoiceRequest,
) -> (SetupActionResult, Option<Pending>) {
    let (path, conf) = (
        state.paths.config.clone(),
        state.pairing_paths.profile_conf.clone(),
    );
    let read = offload(move || {
        let config = Config::read(&path);
        let running = running_profile(&config, &conf);
        let hostname = ados_protocol::reach::system_hostname().unwrap_or_default();
        (config, running, hostname)
    });
    let Some((config, running, hostname)) = read.await else {
        let message = "Profile not saved: the config could not be read";
        return (SetupActionResult::refused(message), None);
    };
    let (leaves, pending) = plan(&config, &running, request);
    let changed = !leaves.is_empty();
    if let Err(reason) = write_leaves(&state.paths.config, leaves).await {
        let message = format!("Profile not saved: {reason}");
        return (SetupActionResult::refused(message), None);
    }
    let profile = request.profile.as_str();
    let role = match request.profile {
        WizardProfile::GroundStation => request.ground_role.unwrap_or(GroundRole::Direct).as_str(),
        _ => "",
    };
    let mut message = if role.is_empty() {
        format!("Profile set to {profile}.")
    } else {
        format!("Profile set to ground station ({role}).")
    };
    if !request.auto_restart {
        message += match pending {
            // A plain restart leaves the old profile's services enabled, so
            // the advice names the switch itself.
            Some(Pending::Switch) => {
                " Apply again with restart on, or run \
                 `sudo /opt/ados/bin/ados-supervisor switch-profile` on the node."
            }
            Some(Pending::Restart) => " Restart the agent to apply.",
            None => "",
        };
    }
    let mut result = SetupActionResult::ok(message)
        .with("profile", profile)
        .with("ground_role", role)
        .with("changed", changed);
    if let Some(pending) = pending {
        result = result.with("restart_required", true);
        if pending == Pending::Switch {
            result = result.with("profile_switch", true);
        }
    }
    let previous = config.text("/agent/profile");
    if let Some(advisory) = name_advisory(previous, &hostname, request.profile) {
        result = result.with("advisory", advisory);
    }
    (result, pending)
}

/// The profile the node runs now, `auto` resolved the way the services resolve
/// it at start, so leaving a detected profile counts as a change.
fn running_profile(config: &Config, profile_conf: &Path) -> String {
    let profile = ados_config::resolve_profile(Some(config.text("/agent/profile")), profile_conf);
    profile.replace('-', "_")
}

/// Make the running node follow a stored change, and say so in `result`. Both
/// commands only queue the work, so the answer leaves before the agent stops.
pub(super) async fn dispatch(pending: Pending, result: &mut SetupActionResult) {
    let unit = format!("--unit={SWITCH_UNIT}");
    let (command, args): (_, Vec<&str>) = match pending {
        Pending::Switch => (
            "systemd-run",
            vec![
                &unit,
                "--collect",
                "--no-block",
                "--quiet",
                SUPERVISOR,
                "switch-profile",
            ],
        ),
        Pending::Restart => ("systemctl", vec!["--no-block", "restart", "ados.target"]),
    };
    let outcome = run(command, &args, &[], Duration::from_secs(10)).await;
    let ok = outcome.success();
    let said = match &outcome {
        _ if ok && pending == Pending::Switch => {
            "profile switch dispatched via systemd-run".to_string()
        }
        _ if ok => "agent restart dispatched via systemctl".to_string(),
        RunOutcome::Exited { stderr, .. } => format!("{command} failed: {}", stderr.trim()),
        RunOutcome::TimedOut => format!("{command} did not answer"),
        RunOutcome::SpawnFailed(e) | RunOutcome::WaitFailed(e) => {
            format!("{command} unavailable: {e}")
        }
    };
    if ok {
        result.message += " Restarting agent.";
    } else {
        result.message += &format!(" Restart failed: {said}.");
    }
    let data = &mut result.data;
    data.insert("auto_restart_attempted".into(), json!(true));
    data.insert("auto_restart_ok".into(), json!(ok));
    data.insert("auto_restart_message".into(), json!(said));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::recording_route_tests::state_for_profile;

    fn request(profile: WizardProfile, role: Option<GroundRole>) -> ProfileChoiceRequest {
        ProfileChoiceRequest {
            profile,
            ground_role: role,
            auto_restart: false,
        }
    }

    #[tokio::test]
    async fn a_ground_station_is_stored_with_its_role() {
        let (_dir, state) = state_for_profile("drone");
        let relay = request(WizardProfile::GroundStation, Some(GroundRole::Relay));
        let (result, pending) = choose(&state, &relay).await;
        assert!(result.ok, "{}", result.message);
        assert_eq!(pending, Some(Pending::Switch));
        assert_eq!(result.data["profile_switch"], true);
        assert!(result.message.contains("switch-profile"));
        let config = Config::read(&state.paths.config);
        assert_eq!(config.text("/agent/profile"), "ground_station");
        assert_eq!(config.text("/ground_station/role"), "relay");
        assert!(config.on("/mavlink/injector_arbitration"));

        // Back to a drone, which the arbitration left on would refuse.
        let (result, _) = choose(&state, &request(WizardProfile::Drone, None)).await;
        assert!(result.ok, "{}", result.message);
        assert_eq!(result.data["ground_role"], "");
        let config = Config::read(&state.paths.config);
        assert_eq!(config.text("/agent/profile"), "drone");
        assert!(!config.on("/mavlink/injector_arbitration"));
    }

    #[test]
    fn only_what_differs_is_written() {
        let config = Config::of(
            "agent:\n  profile: ground_station\nground_station:\n  role: relay\n\
             mavlink:\n  injector_arbitration: false\n",
        );
        let relay = request(WizardProfile::GroundStation, Some(GroundRole::Relay));
        // A ground station that stays one keeps arbitration off.
        assert_eq!(plan(&config, "ground_station", &relay), (vec![], None));
        let direct = request(WizardProfile::GroundStation, None);
        let (leaves, pending) = plan(&config, "ground_station", &direct);
        assert_eq!(leaves, [(ROLE, Some(json!("direct")))]);
        assert_eq!(pending, Some(Pending::Restart));
    }

    #[test]
    fn leaving_a_detected_profile_is_a_switch() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("profile.conf");
        std::fs::write(&conf, "profile: ground_station\n").unwrap();
        let config = Config::of("agent:\n  profile: auto\n");
        let running = running_profile(&config, &conf);
        assert_eq!(running, "ground_station");
        let (_, pending) = plan(&config, &running, &request(WizardProfile::Drone, None));
        assert_eq!(pending, Some(Pending::Switch));
        let same = request(WizardProfile::GroundStation, None);
        let (leaves, pending) = plan(&config, &running, &same);
        assert_eq!(leaves[0].0, PROFILE);
        assert_eq!(pending, None);
    }

    #[test]
    fn a_name_that_disagrees_is_mentioned_on_the_first_choice_only() {
        let drone = WizardProfile::Drone;
        let advice = name_advisory("auto", "gs-field", drone).unwrap();
        assert_eq!(advice["hostname_suggests"], "ground_station");
        assert!(name_advisory("ground_station", "gs-field", drone).is_none());
        assert!(name_advisory("auto", "drone-1", drone).is_none());
        assert!(name_advisory("auto", "node", drone).is_none());
    }

    #[test]
    fn an_unknown_profile_or_role_does_not_parse() {
        let parse = |body: Value| serde_json::from_value::<ProfileChoiceRequest>(body);
        assert!(parse(json!({"profile": "visor"})).is_ok());
        assert!(parse(json!({"profile": "toaster"})).is_err());
        let bad_role = json!({"profile": "ground_station", "ground_role": "chief"});
        assert!(parse(bad_role).is_err());
    }
}
