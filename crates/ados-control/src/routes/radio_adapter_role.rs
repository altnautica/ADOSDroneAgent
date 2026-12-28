//! `PUT /api/v1/radio/adapters/role` — give one adapter a role, and put it on a
//! radio group.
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

use ados_config::store::{section, update_config};
use ados_control_core::state::AppState;
use ados_link_model::config::group_number;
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
    /// The radio group (`g1` to `g4`) it is on; `null` pairs it automatically.
    /// Left out, the stored choice stays.
    #[serde(default, deserialize_with = "given")]
    #[schemars(with = "Option<String>")]
    pub group: Option<Option<String>>,
}

/// A key that is there, `null` or not.
fn given<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

/// The stored assignment.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AdapterRoleWritten {
    /// The matcher key the entry is stored under (`usb_path` or `mac`).
    pub matched_by: String,
    /// The matcher value.
    pub matcher: String,
    pub role: AdapterRole,
    /// The radio group stored for it, `null` when it is paired automatically.
    pub group: Option<String>,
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
    let unknown = |id: &str| group_number(id).is_none();
    if matches!(&update.group, Some(Some(id)) if unknown(id)) {
        return Err(invalid("group must be g1, g2, g3, g4 or null"));
    }
    let role = update.role;
    let mut group = None;
    update_config(config_path, |root| {
        group = assign(section(root, "radio"), key, &value, update);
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
        group,
        restart_required: true,
    }))
}

/// Set the role, and the group when one is given, of the `radio.adapters` entry
/// matched by `key: value`, appending one when none is. A MAC compares
/// case-insensitively. The group the entry has afterwards.
fn assign(radio: &mut Mapping, key: &str, value: &str, to: &AdapterRoleUpdate) -> Option<String> {
    let list = radio
        .entry(Yaml::String("adapters".into()))
        .or_insert_with(|| Yaml::Sequence(Vec::new()));
    if !list.is_sequence() {
        *list = Yaml::Sequence(Vec::new());
    }
    let Yaml::Sequence(entries) = list else {
        unreachable!("the node was just made a sequence")
    };
    let matches = |entry: &Yaml| {
        entry.is_mapping()
            && entry
                .get("match")
                .and_then(|m| m.get(key))
                .and_then(Yaml::as_str)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case(value))
    };
    let at = entries.iter().position(matches).unwrap_or_else(|| {
        let mut matcher = Mapping::new();
        matcher.insert(key.into(), value.into());
        let mut entry = Mapping::new();
        entry.insert("match".into(), Yaml::Mapping(matcher));
        entries.push(Yaml::Mapping(entry));
        entries.len() - 1
    });
    let entry = entries[at].as_mapping_mut()?;
    entry.insert("role".into(), to.role.as_str().into());
    match &to.group {
        Some(Some(id)) => {
            entry.insert("group".into(), id.as_str().into());
        }
        Some(None) => {
            entry.remove("group");
        }
        None => {}
    }
    entry.get("group").and_then(Yaml::as_str).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_link_model::config::RadioAdaptersConfig;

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
    fn a_group_is_set_kept_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        let group = |body| put(&cfg, body).unwrap().0.group;
        let g2 = Some("g2".to_owned());
        assert_eq!(
            group(json!({"usb_path": "1-1.2", "role": "rx", "group": "g2"})),
            g2
        );
        assert_eq!(group(json!({"usb_path": "1-1.2", "role": "rxtx"})), g2);
        let back = RadioAdaptersConfig::load_from(&cfg);
        assert_eq!(back.adapters[0].group, g2);
        assert_eq!(back.adapters[0].role, AdapterRole::Rxtx);
        let refused = put(
            &cfg,
            json!({"usb_path": "1-1.2", "role": "rx", "group": "g7"}),
        );
        assert_eq!(
            refused.unwrap_err().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            group(json!({"usb_path": "1-1.2", "role": "rx", "group": null})),
            None
        );
        assert_eq!(RadioAdaptersConfig::load_from(&cfg).adapters[0].group, None);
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
