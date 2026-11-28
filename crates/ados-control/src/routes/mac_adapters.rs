//! Stable-MAC adapter read: the per-adapter pin verdicts (GET).
//!
//! An onboard adapter with no efuse MAC randomizes its address each driver load.
//! The agent tracks each adapter's stable-MAC verdict (stable / pinned / a learner
//! candidate / deferred) in an on-disk state file the installer step + the
//! supervisor reconciler write. This route exposes that state to the GCS Network
//! panel over the LAN.
//!
//! - **`GET /api/v1/network/mac/adapters`** — read the per-adapter verdicts. Returns
//!   `{"version": N, "adapters": [...]}`; an empty list on a board with no tracked
//!   adapters. Each adapter is the camelCase projection of one state-file entry.
//!
//! ## The projection lives in `ados-macpin`, not here
//!
//! Three surfaces need it: this route, `/api/status/full`'s `macStability` block,
//! and the cloud heartbeat's. It therefore lives in the crate that owns the state
//! file (`ados_macpin::engine::adapters_camel_from` /
//! [`ados_macpin::engine::state_json_to_camel`]) and this route projects through
//! it. Until those two producers existed the GCS's six readers of `macStability`
//! — the adapter-stability card, the MAC-pin settings section, the radio-network
//! health panel — had no producer on either transport and rendered nothing, while
//! this route sat here unfetched.
//!
//! ## Why this ports cleanly to the native front
//!
//! It is a pure read with no side effect: read the on-disk state file (the same
//! `mac-pins.state` the sibling MAC-pin write route reads for its
//! learner-candidate fallback) and map each entry to camelCase — it never
//! enumerates live adapters, runs a command, or mutates anything. The state-file
//! seam is `ados_config::mac_pin::MAC_PINS_STATE`, overridable via `ADOS_MAC_PINS_STATE` for
//! tests, exactly as `mac_pin.rs` resolves it.
//!
//! ## The camelCase projection
//!
//! Each state-file adapter dict is reduced to:
//! - Always present: `name`, `vidpid`, `usbPath`, `state` (each carried through
//!   verbatim, so a missing source key renders JSON `null`), and `appliedLive` (a
//!   bool, the source `applied_live` coerced to a boolean with a `false` default).
//! - Present only when the source value is non-null: `source`, `pinnedMac`
//!   (`pinned_mac`), `lastSeenMac` (`last_seen_mac`), `linkFile` (`link_file`),
//!   `deferredReason` (`deferred_reason`). A `null` source value omits the key (a
//!   present-but-falsy value like an empty string is still emitted).
//!
//! A non-object entry in the source list is skipped. An absent / malformed state
//! file reads as no document, so the body is `{"version": 1, "adapters": []}`
//! (`version` defaults to 1).

use std::path::{Path, PathBuf};

use axum::response::Response;
use axum::Json;
use serde_json::Value;

use ados_config::mac_pin::MAC_PINS_STATE;
use ados_macpin::engine::{read_state, state_json_to_camel};

/// The on-disk state file with the per-adapter verdicts (`/etc/ados/mac-pins.state`),
/// the same file the installer step + supervisor reconciler write and the heartbeat
/// reads. Overridable via `ADOS_MAC_PINS_STATE` for tests, resolved identically to
/// the sibling MAC-pin write route so both read one source of truth.
pub(crate) fn state_file_path() -> PathBuf {
    PathBuf::from(
        std::env::var("ADOS_MAC_PINS_STATE").unwrap_or_else(|_| MAC_PINS_STATE.to_string()),
    )
}

/// `GET /api/v1/network/mac/adapters` → the per-adapter stable-MAC verdicts.
///
/// Reads the on-disk state file and maps each adapter entry to the camelCase
/// shape the GCS reads, returning `{"version": N, "adapters": [...]}`. An absent
/// state file (nothing tracked yet) yields `{"version": 1, "adapters": []}`; a
/// present but unreadable or malformed one is a `503`. A pure read — no live
/// enumeration, no command, no mutation.
#[allow(clippy::result_large_err)]
pub async fn get_mac_adapters() -> Result<Json<MacAdapters>, Response> {
    adapters_view(&state_file_path()).map(Json).ok_or_else(|| {
        ados_control_core::routes::detail(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "the MAC-pin state file could not be read",
        )
    })
}

/// `GET /api/v1/network/mac/adapters`. Fields in sorted wire order.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct MacAdapters {
    /// Per-adapter verdicts in the camelCase shape the MAC-pin engine projects
    /// (the same rows the heartbeat carries).
    pub adapters: Vec<Value>,
    /// The state file's schema version (1 when absent).
    pub version: Value,
}

/// The adapter-read logic against an explicit state-file path. The public handler
/// resolves the path from the env / default; this takes it directly so a test can
/// point it at a temp file without mutating process-global env.
fn adapters_view(state_path: &Path) -> Option<MacAdapters> {
    let raw = read_state(state_path);
    // No state file is the fresh-node fact "nothing tracked yet"; a file that
    // exists but cannot be read or parsed is not, and an empty list would hide
    // every pinned adapter.
    if raw.is_none() && state_path.exists() {
        return None;
    }
    // `version` defaults to 1; an absent /
    // malformed document is treated as an empty `{}` for both the version default
    // and the empty adapter list.
    let version = raw
        .as_ref()
        .and_then(|d| d.get("version"))
        .cloned()
        .unwrap_or(Value::from(1));
    let adapters: Vec<Value> = state_json_to_camel(raw.as_ref());
    Some(MacAdapters { adapters, version })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The typed view as the JSON value clients read, checked for sorted key
    /// order (its pre-typing wire bytes).
    fn adapters_view(state_path: &Path) -> Option<Value> {
        super::adapters_view(state_path).map(|typed| {
            crate::routes::wire::assert_sorted_wire(&typed);
            serde_json::to_value(typed).unwrap()
        })
    }

    /// The served view for a readable state file.
    fn body(view: Option<Value>) -> Value {
        view.expect("a readable state file yields a view")
    }

    #[test]
    fn an_absent_state_file_is_version_one_and_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("absent.state");
        let out = body(adapters_view(&state));
        assert_eq!(out, json!({ "version": 1, "adapters": [] }));
    }

    #[test]
    fn a_malformed_state_file_is_unreadable_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("bad.state");
        std::fs::write(&state, "{not json").unwrap();
        assert_eq!(adapters_view(&state), None);
    }

    #[test]
    fn an_empty_adapters_list_passes_through_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("empty.state");
        std::fs::write(
            &state,
            serde_json::to_string(&json!({"version": 3, "adapters": []})).unwrap(),
        )
        .unwrap();
        let out = body(adapters_view(&state));
        assert_eq!(out, json!({ "version": 3, "adapters": [] }));
    }

    #[test]
    fn a_full_adapter_carries_every_optional_key_in_camel_case() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("full.state");
        std::fs::write(
            &state,
            serde_json::to_string(&json!({
                "version": 2,
                "adapters": [{
                    "name": "wlan0",
                    "vidpid": "0bda:a81a",
                    "usb_path": "1-1.2",
                    "state": "pinned",
                    "applied_live": true,
                    "source": "learner",
                    "pinned_mac": "02:c6:75:83:1a:3e",
                    "last_seen_mac": "aa:bb:cc:dd:ee:ff",
                    "link_file": "/etc/systemd/network/10-ados-wlan0.link",
                    "deferred_reason": "management interface",
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let out = body(adapters_view(&state));
        assert_eq!(
            out,
            json!({
                "version": 2,
                "adapters": [{
                    "name": "wlan0",
                    "vidpid": "0bda:a81a",
                    "usbPath": "1-1.2",
                    "state": "pinned",
                    "appliedLive": true,
                    "source": "learner",
                    "pinnedMac": "02:c6:75:83:1a:3e",
                    "lastSeenMac": "aa:bb:cc:dd:ee:ff",
                    "linkFile": "/etc/systemd/network/10-ados-wlan0.link",
                    "deferredReason": "management interface",
                }],
            })
        );
    }

    #[test]
    fn a_minimal_adapter_omits_absent_optionals_and_keeps_the_required_keys() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("min.state");
        // Only the required-source keys; the five optionals are absent, and
        // applied_live is absent so it defaults to false.
        std::fs::write(
            &state,
            serde_json::to_string(&json!({
                "version": 1,
                "adapters": [{
                    "name": "eth0",
                    "vidpid": null,
                    "usb_path": null,
                    "state": "stable",
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let out = body(adapters_view(&state));
        let adapters = out["adapters"].as_array().unwrap();
        assert_eq!(adapters.len(), 1);
        let a = adapters[0].as_object().unwrap();
        // The required keys are present (vidpid/usbPath render JSON null when the
        // source key is null).
        assert_eq!(a.get("name"), Some(&json!("eth0")));
        assert_eq!(a.get("vidpid"), Some(&Value::Null));
        assert_eq!(a.get("usbPath"), Some(&Value::Null));
        assert_eq!(a.get("state"), Some(&json!("stable")));
        // applied_live absent → false.
        assert_eq!(a.get("appliedLive"), Some(&Value::Bool(false)));
        // The five optionals are omitted entirely (not null).
        for k in [
            "source",
            "pinnedMac",
            "lastSeenMac",
            "linkFile",
            "deferredReason",
        ] {
            assert!(!a.contains_key(k), "{k} should be omitted when absent");
        }
        // Exactly the five required keys remain.
        assert_eq!(a.len(), 5);
    }

    #[test]
    fn a_null_optional_value_is_omitted_not_emitted_as_null() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("nullopt.state");
        std::fs::write(
            &state,
            serde_json::to_string(&json!({
                "version": 1,
                "adapters": [{
                    "name": "wlan1",
                    "vidpid": "0bda:8812",
                    "usb_path": "1-1.3",
                    "state": "learner",
                    "applied_live": false,
                    // present-but-null → omitted (the `is not None` guard).
                    "pinned_mac": null,
                    // present-but-non-null falsy → still emitted.
                    "source": "",
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let out = body(adapters_view(&state));
        let a = out["adapters"][0].as_object().unwrap();
        assert!(!a.contains_key("pinnedMac"), "a null optional is omitted");
        // An empty-string source is non-null, so it is emitted verbatim.
        assert_eq!(a.get("source"), Some(&json!("")));
    }

    #[test]
    fn a_non_dict_entry_in_the_adapters_list_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("mixed.state");
        std::fs::write(
            &state,
            serde_json::to_string(&json!({
                "version": 1,
                "adapters": [
                    "not-a-dict",
                    42,
                    {"name": "wlan0", "vidpid": "x", "usb_path": "y", "state": "stable"},
                ],
            }))
            .unwrap(),
        )
        .unwrap();
        let out = body(adapters_view(&state));
        let adapters = out["adapters"].as_array().unwrap();
        // Only the one dict survives the isinstance(a, dict) filter.
        assert_eq!(adapters.len(), 1);
        assert_eq!(adapters[0]["name"], json!("wlan0"));
    }
}
