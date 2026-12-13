//! `PUT /api/v1/radio/adapters/role` — give one adapter a role.
//!
//! The operator's choice is stored in `radio.adapters` (matched by USB path or
//! MAC, the same matcher the resolver uses), merged surgically through the
//! config store: an entry with the same matcher takes the new role and keeps
//! its antenna label, otherwise one is appended. Roles are never switched
//! silently: the radio services read the list when they start, so the answer
//! says a restart applies it.

use std::path::Path;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_norway::{Mapping, Value as Yaml};

use ados_control_core::config_store::{section, update_config};
use ados_control_core::state::AppState;
use ados_protocol::radio_adapters::AdapterRole;

/// The `PUT .../adapters/role` body: exactly one matcher and the role.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AdapterRoleUpdate {
    /// The adapter's USB topology path.
    #[serde(default)]
    pub usb_path: Option<String>,
    /// The adapter's MAC address.
    #[serde(default)]
    pub mac: Option<String>,
    pub role: AdapterRole,
}

/// The stored assignment.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AdapterRoleWritten {
    /// The matcher key the entry is stored under (`usb_path` or `mac`).
    pub matched_by: String,
    /// The matcher value.
    pub matcher: String,
    pub role: AdapterRole,
    /// The radio services apply roles when they start.
    pub restart_required: bool,
}

/// `PUT /api/v1/radio/adapters/role` → the stored assignment. A body with no
/// matcher or both is a 422 and nothing is written.
#[allow(clippy::result_large_err)]
pub async fn put_adapter_role(
    State(state): State<AppState>,
    Json(update): Json<AdapterRoleUpdate>,
) -> Result<Json<AdapterRoleWritten>, Response> {
    put_adapter_role_at(&state.paths.config, &update)
}

fn nonempty(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn invalid(message: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"detail": {"error": {"code": "E_INVALID_ADAPTER_ROLE", "message": message}}})),
    )
        .into_response()
}

#[allow(clippy::result_large_err)]
pub(crate) fn put_adapter_role_at(
    config_path: &Path,
    update: &AdapterRoleUpdate,
) -> Result<Json<AdapterRoleWritten>, Response> {
    let (key, value) = match (nonempty(&update.usb_path), nonempty(&update.mac)) {
        (Some(p), None) => ("usb_path", p.to_owned()),
        (None, Some(m)) => ("mac", m.to_ascii_uppercase()),
        _ => return Err(invalid("give exactly one of usb_path or mac")),
    };
    let role = update.role;
    update_config(config_path, |root| {
        set_role(section(root, "radio"), key, &value, role);
        Ok(())
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": {"error": {"code": "E_CONFIG_WRITE_FAILED", "message": e.to_string()}}})),
        )
            .into_response()
    })?;
    Ok(Json(AdapterRoleWritten {
        matched_by: key.to_owned(),
        matcher: value,
        role,
        restart_required: true,
    }))
}

/// Set the role of the `radio.adapters` entry matched by `key: value`,
/// appending one when none is. A MAC compares case-insensitively.
fn set_role(radio: &mut Mapping, key: &str, value: &str, role: AdapterRole) {
    let list = radio
        .entry(Yaml::String("adapters".into()))
        .or_insert_with(|| Yaml::Sequence(Vec::new()));
    if !list.is_sequence() {
        *list = Yaml::Sequence(Vec::new());
    }
    let Yaml::Sequence(entries) = list else {
        unreachable!("the node was just made a sequence")
    };
    let role_value = Yaml::String(role.as_str().into());
    let matches = |entry: &Yaml| {
        entry
            .get("match")
            .and_then(|m| m.get(key))
            .and_then(Yaml::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(value))
    };
    if let Some(Yaml::Mapping(entry)) = entries.iter_mut().find(|e| matches(e)) {
        entry.insert(Yaml::String("role".into()), role_value);
        return;
    }
    let mut matcher = Mapping::new();
    matcher.insert(Yaml::String(key.into()), Yaml::String(value.into()));
    let mut entry = Mapping::new();
    entry.insert(Yaml::String("match".into()), Yaml::Mapping(matcher));
    entry.insert(Yaml::String("role".into()), role_value);
    entries.push(Yaml::Mapping(entry));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_radio::config::RadioAdaptersConfig;

    #[allow(clippy::result_large_err)]
    fn put(cfg: &Path, body: serde_json::Value) -> Result<Json<AdapterRoleWritten>, Response> {
        put_adapter_role_at(cfg, &serde_json::from_value(body).unwrap())
    }

    #[test]
    fn a_role_is_stored_and_read_back_by_the_resolver_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(
            &cfg,
            "agent:\n  name: gs\nradio:\n  adapters:\n    - match: { usb_path: \"1-1.2\" }\n      role: rxtx\n      antenna: omni\n",
        )
        .unwrap();
        let written = put(&cfg, json!({"usb_path": "1-1.3", "role": "survey"})).unwrap();
        assert_eq!(written.matched_by, "usb_path");
        assert!(written.restart_required);
        let _ = put(&cfg, json!({"usb_path": "1-1.2", "role": "mesh"})).unwrap();

        let back = RadioAdaptersConfig::load_from(&cfg);
        assert_eq!(back.adapters.len(), 2, "one entry per adapter");
        assert_eq!(back.path_for(AdapterRole::Survey).as_deref(), Some("1-1.3"));
        assert_eq!(back.path_for(AdapterRole::Mesh).as_deref(), Some("1-1.2"));
        assert_eq!(
            back.adapters[0].antenna.as_deref(),
            Some("omni"),
            "the antenna stays"
        );
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("name: gs"), "other keys survive: {text}");
    }

    #[test]
    fn a_mac_matches_whatever_its_case() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        let _ = put(&cfg, json!({"mac": "aa:bb:cc:dd:ee:01", "role": "rx"})).unwrap();
        let _ = put(&cfg, json!({"mac": "AA:BB:CC:DD:EE:01", "role": "idle"})).unwrap();
        let back = RadioAdaptersConfig::load_from(&cfg);
        assert_eq!(back.adapters.len(), 1);
        assert_eq!(back.adapters[0].role, AdapterRole::Idle);
    }

    #[test]
    fn a_body_without_exactly_one_matcher_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        for body in [
            json!({"role": "rx"}),
            json!({"usb_path": " ", "role": "rx"}),
            json!({"usb_path": "1-1", "mac": "aa:bb:cc:dd:ee:01", "role": "rx"}),
        ] {
            let resp = put(&cfg, body).unwrap_err();
            assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        }
        assert!(!cfg.exists());
    }
}
