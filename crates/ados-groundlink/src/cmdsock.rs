//! Operator command socket for the ground-station data-plane.
//!
//! The gateway preference and the WFB pair-key install / unpair are operator
//! on-demand actions the REST layer drives. The native front has no in-process
//! Python pair manager to call, so it forwards each action to this socket; the
//! running `ados-groundlink` service applies it (it owns the receive plane and
//! restarts the role's WFB plane to pick up a fresh key).
//!
//! Role transitions are not served here. A transition stops the role's units,
//! and this socket lives inside one of them, so the supervisor executes them
//! (its control socket's `set_role` op).
//!
//! Wire protocol (mirrors the radio + Wi-Fi command sockets): one
//! newline-terminated JSON request, one newline-terminated JSON reply per
//! connection, then close.
//!
//! ```text
//! {"op":"set_gateway_preference","mode":"pinned","pinned_mac":"aa:bb:..."}
//!     -> {"ok":true,"mode":"pinned","pinned_mac":"aa:bb:...","persisted":true}
//!     -> {"ok":false,"error":"E_BATCTL_UNAVAILABLE"}   (batctl missing)
//! {"op":"pair_keypair","blob_b64":"...","peer_device_id":null}
//!     -> {"ok":true,"paired":true,"paired_with_device_id":null,
//!         "paired_at":"...","fingerprint":"...","role":"gs"}
//!     -> {"ok":false,"error":"E_INVALID_KEY_BLOB"}     (bad blob)
//! {"op":"unpair"}
//!     -> {"ok":true,"paired":false,"role":"gs"}
//! {"op":"uplink_take","holder_device_id":"...","holder_name":"...",
//!  "phone_key":"<fingerprint>","yield_url":"http://..."}
//!     -> {"ok":true,"state":"standby","uplink":{...}}   (both wfb_tx exited)
//!     -> {"ok":false,"error":"E_BIND_ACTIVE","detail":"<one sentence>"}
//! {"op":"uplink_give_back","holder_device_id":"...","phone_key":"..."}
//!     -> {"ok":true,"state":"transmitting","uplink":{...}}
//! {"op":"uplink_take_back","phone_key":"<holder told>"|null,"phone_confirmed":true}
//!     -> {"ok":true,"state":"transmitting","uplink":{...}}
//!     -> {"ok":false,"error":"E_UPLINK_CHANGED",...}   (a holder it did not tell)
//! {"op":"uplink_status"}
//!     -> {"ok":true,"state":"standby","uplink":{...},"holder_phone_key":"...","yield_url":"..."}
//! {"op":"group_move_begin","slot":3,"to":"g2"}
//!     -> {"ok":true}
//!     -> {"ok":false,"error":"E_MOVE_REFUSED","detail":"<one sentence>"}
//! {"op":"group_move_told","slot":3,"settles_at_ms":1767000000000}
//! {"op":"group_move_end","slot":3}
//!     -> {"ok":true}
//! ```
//!
//! `ok:false` carries the apply-time error code so the REST layer can map it to a
//! 4xx/5xx. A parse / encode failure yields a transport `ok:false`. The gateway
//! preference is a stateless file+batctl operation, so the socket holds no
//! manager instances; it dispatches each op directly. The uplink ops act on the
//! process's [`crate::uplink`] state (see `uplink_ops`), the group ops on its
//! [`crate::groups`] board, whose sidecar shows how a move goes on.

use std::path::Path;

use ados_protocol::commands::{self, GroundlinkCommand};
use ados_protocol::ipc::{bind_command_socket, serve_rpc};
use serde_json::{json, Value};

use crate::pair_state;

pub mod uplink_ops;

/// Cap on a single request line so a malformed client can't grow the buffer.
const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Bind the command socket and serve requests until the listener errors. Run as
/// its own task from the service main loop. The shared helper removes a stale
/// socket first and chmods it 0660 (root-owned; the api service runs as root on
/// target). Each connection is one newline-terminated JSON request → one
/// newline-terminated JSON response, then close (the radio + Wi-Fi command
/// sockets' framing). Returns only on a bind error. `direct_role` says whether
/// this service transmits for a fleet, which a phone's take requires.
pub async fn serve(sock_path: &Path, direct_role: bool) -> std::io::Result<()> {
    let listener = bind_command_socket(sock_path, 0o660)?;
    tracing::info!(path = %sock_path.display(), "groundlink command socket listening");

    serve_rpc(
        listener,
        MAX_REQUEST_BYTES,
        move |req: Vec<u8>| async move {
            let resp = dispatch(&req, direct_role).await;
            serde_json::to_vec(&resp)
                .unwrap_or_else(|_| br#"{"ok":false,"error":"E_ENCODE"}"#.to_vec())
        },
    )
    .await;
    Ok(())
}

/// A parsed + field-validated command, ready to apply. Parsing this OUT of the
/// raw bytes is pure (no I/O), so a malformed request is rejected before any
/// side effect.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    SetGatewayPreference {
        mode: String,
        pinned_mac: Option<String>,
    },
    PairKeypair {
        blob_b64: String,
        peer_device_id: Option<String>,
    },
    Unpair,
    Group(GroupCommand),
    Uplink(uplink_ops::UplinkCommand),
}

/// A step of moving a drone to another radio group.
#[derive(Debug, PartialEq, Eq)]
enum GroupCommand {
    Begin { slot: u8, to: String },
    Told { slot: u8, settles_at_ms: u64 },
    End { slot: u8 },
}

/// The outcome of parsing a request line: an apply-ready [`Command`], or a
/// terminal reply for a malformed/unknown request.
enum Parsed {
    Cmd(Command),
    Reply(Value),
}

/// Parse + field-validate one request line. Pure: no I/O, fully unit-testable. A
/// bad-JSON / missing-field / unknown-op request resolves to a terminal reply.
fn parse_command(line: &[u8]) -> Parsed {
    match commands::parse(line) {
        Ok(GroundlinkCommand::SetGatewayPreference { mode, pinned_mac }) => match mode {
            Some(mode) if matches!(mode.as_str(), "auto" | "pinned" | "off") => {
                Parsed::Cmd(Command::SetGatewayPreference {
                    mode,
                    pinned_mac: pinned_mac.filter(|m| !m.is_empty()),
                })
            }
            _ => Parsed::Reply(json!({"ok": false, "error": "E_INVALID_MODE"})),
        },
        Ok(GroundlinkCommand::PairKeypair {
            blob_b64,
            peer_device_id,
        }) => match blob_b64 {
            Some(blob_b64) if !blob_b64.is_empty() => Parsed::Cmd(Command::PairKeypair {
                blob_b64,
                peer_device_id: peer_device_id.filter(|p| !p.is_empty()),
            }),
            _ => Parsed::Reply(json!({"ok": false, "error": "E_BLOB_REQUIRED"})),
        },
        Ok(GroundlinkCommand::Unpair {}) => Parsed::Cmd(Command::Unpair),
        Ok(GroundlinkCommand::GroupMoveBegin {
            slot: Some(slot),
            to: Some(to),
        }) => Parsed::Cmd(Command::Group(GroupCommand::Begin { slot, to })),
        Ok(GroundlinkCommand::GroupMoveTold {
            slot: Some(slot),
            settles_at_ms: Some(settles_at_ms),
        }) => Parsed::Cmd(Command::Group(GroupCommand::Told {
            slot,
            settles_at_ms,
        })),
        Ok(GroundlinkCommand::GroupMoveEnd { slot: Some(slot) }) => {
            Parsed::Cmd(Command::Group(GroupCommand::End { slot }))
        }
        Ok(
            GroundlinkCommand::GroupMoveBegin { .. }
            | GroundlinkCommand::GroupMoveTold { .. }
            | GroundlinkCommand::GroupMoveEnd { .. },
        ) => Parsed::Reply(json!({
            "ok": false, "error": "E_BAD_REQUEST", "detail": "A field of the move is missing.",
        })),
        Ok(uplink) => match uplink_ops::validate(uplink) {
            Ok(cmd) => Parsed::Cmd(Command::Uplink(cmd)),
            Err(reply) => Parsed::Reply(reply),
        },
        Err(e) => Parsed::Reply(e.reply()),
    }
}

/// Parse + route one request. The parse half is pure (covered by the
/// `parse_command` tests); the apply half does file + systemctl work, covered
/// on-rig + by the apply-path unit tests.
async fn dispatch(line: &[u8], direct_role: bool) -> Value {
    match parse_command(line) {
        Parsed::Cmd(c) => apply(c, direct_role).await,
        Parsed::Reply(v) => v,
    }
}

/// Apply a validated command and return the reply object (with the transport
/// `ok` flag stamped). The reply body matches the field shape the REST route
/// projects, so the front strips the `ok` flag and returns the rest verbatim.
async fn apply(cmd: Command, direct_role: bool) -> Value {
    match cmd {
        Command::Group(cmd) => apply_group(crate::groups::board(), cmd),
        Command::Uplink(cmd) => uplink_ops::apply(cmd, direct_role).await,
        Command::SetGatewayPreference { mode, pinned_mac } => {
            apply_gateway_preference(&mode, pinned_mac.as_deref()).await
        }
        Command::PairKeypair {
            blob_b64,
            peer_device_id,
        } => match pair_state::apply_keypair_gs(&blob_b64, peer_device_id.as_deref()).await {
            Ok(reply) => {
                let mut v = reply;
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("ok".to_string(), json!(true));
                }
                v
            }
            Err(pair_state::PairError::BadBase64(msg)) => {
                json!({"ok": false, "error": "E_BLOB_BASE64", "message": msg})
            }
            Err(pair_state::PairError::BadBlob(msg)) => {
                json!({"ok": false, "error": "E_INVALID_KEY_BLOB", "message": msg})
            }
            Err(pair_state::PairError::Io(msg)) => {
                json!({"ok": false, "error": "E_PAIR_FAILED", "message": msg})
            }
        },
        Command::Unpair => match pair_state::unpair_gs().await {
            Ok(reply) => {
                let mut v = reply;
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("ok".to_string(), json!(true));
                }
                v
            }
            Err(msg) => json!({"ok": false, "error": "E_UNPAIR_FAILED", "message": msg}),
        },
    }
}

fn apply_group(board: &crate::groups::GroupBoard, cmd: GroupCommand) -> Value {
    let refused =
        |detail: String| json!({"ok": false, "error": "E_MOVE_REFUSED", "detail": detail});
    match cmd {
        GroupCommand::Begin { slot, to } => match board.begin_move(slot, &to) {
            Ok(()) => json!({"ok": true}),
            Err(e) => refused(e.0),
        },
        GroupCommand::Told {
            slot,
            settles_at_ms,
        } if !board.told_move(slot, settles_at_ms) => refused("The drone is not moving.".into()),
        GroupCommand::Told { .. } => json!({"ok": true}),
        GroupCommand::End { slot } => {
            board.end_move(slot);
            json!({"ok": true})
        }
    }
}

/// Persist the gateway preference + apply the batman gateway mode. Writes
/// `/etc/ados/mesh/gateway.json` (atomic, sorted keys) then `batctl gw_mode off|client`
/// (+ `gw_sel <mac>` when pinned). The persist runs first; a persist failure still
/// applies but surfaces `persist_error`. A missing `batctl` (the spawn fails) maps to
/// `E_BATCTL_UNAVAILABLE`.
async fn apply_gateway_preference(mode: &str, pinned_mac: Option<&str>) -> Value {
    use std::time::Duration;

    use crate::mesh::batctl;
    use crate::paths::MESH_GATEWAY_JSON;

    // Persist first. A write failure is surfaced but does not abort the apply
    // (some kernels have /etc read-only briefly on upgrade).
    let persist_error = write_gateway_json(Path::new(MESH_GATEWAY_JSON), mode, pinned_mac).err();

    // Apply via batctl. The Python catches `FileNotFoundError` from the spawn and
    // raises 503 E_BATCTL_UNAVAILABLE; the batctl wrapper returns rc 127 ("not
    // found") on a spawn failure, which is how we detect the same condition.
    let (rc, _out, _err) = if mode == "off" {
        batctl::run("batctl", &["gw_mode", "off"], Duration::from_secs(5)).await
    } else {
        let r = batctl::run("batctl", &["gw_mode", "client"], Duration::from_secs(5)).await;
        if r.0 == 127 {
            r
        } else if mode == "pinned" {
            if let Some(mac) = pinned_mac {
                let _ = batctl::run("batctl", &["gw_sel", mac], Duration::from_secs(5)).await;
            }
            r
        } else {
            r
        }
    };
    if rc == 127 {
        return json!({"ok": false, "error": "E_BATCTL_UNAVAILABLE"});
    }

    let mut resp = serde_json::Map::new();
    resp.insert("ok".to_string(), json!(true));
    resp.insert("mode".to_string(), json!(mode));
    resp.insert(
        "pinned_mac".to_string(),
        pinned_mac.map(Value::from).unwrap_or(Value::Null),
    );
    resp.insert("persisted".to_string(), json!(persist_error.is_none()));
    if let Some(err) = persist_error {
        resp.insert("persist_error".to_string(), json!(err));
    }
    Value::Object(resp)
}

/// Write `gateway.json` atomically with sorted keys, matching the FastAPI
/// `json.dumps({"mode","pinned_mac"}, sort_keys=True)` + tmp+rename. Returns the
/// OS error string on a write fault so the caller can surface `persist_error`.
///
/// The Python `json.dumps(..., sort_keys=True)` uses the default `", "` / `": "`
/// separators, so the on-disk bytes carry a space after each `:` and `,`. The
/// body is built by hand to reproduce that spacing exactly (serde_json's compact
/// form drops the spaces); `mode` precedes `pinned_mac` per `sort_keys=True`.
fn write_gateway_json(path: &Path, mode: &str, pinned_mac: Option<&str>) -> Result<(), String> {
    let body = format!(
        "{{\"mode\": {}, \"pinned_mac\": {}}}",
        json!(mode),
        match pinned_mac {
            Some(m) => json!(m),
            None => Value::Null,
        }
    );
    ados_protocol::sidecar::write_atomic(path, body.as_bytes(), 0o644).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(line: &[u8]) -> Value {
        match parse_command(line) {
            Parsed::Reply(v) => v,
            Parsed::Cmd(c) => panic!("expected an early reply, got command {c:?}"),
        }
    }

    fn cmd(line: &[u8]) -> Command {
        match parse_command(line) {
            Parsed::Cmd(c) => c,
            Parsed::Reply(v) => panic!("expected a command, got reply {v}"),
        }
    }

    #[test]
    fn bad_json_is_rejected_before_any_side_effect() {
        let v = reply(b"not json");
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().starts_with("E_BAD_REQUEST"));
    }

    #[test]
    fn unknown_op_is_rejected() {
        let v = reply(br#"{"op":"frob"}"#);
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().starts_with("E_UNKNOWN_OP"));
    }

    #[test]
    fn gateway_preference_validates_the_mode() {
        assert_eq!(
            reply(br#"{"op":"set_gateway_preference"}"#)["error"],
            "E_INVALID_MODE"
        );
        assert_eq!(
            reply(br#"{"op":"set_gateway_preference","mode":"bogus"}"#)["error"],
            "E_INVALID_MODE"
        );
        assert_eq!(
            cmd(br#"{"op":"set_gateway_preference","mode":"off"}"#),
            Command::SetGatewayPreference {
                mode: "off".to_string(),
                pinned_mac: None,
            }
        );
        // An empty pinned_mac normalises to None.
        assert_eq!(
            cmd(br#"{"op":"set_gateway_preference","mode":"pinned","pinned_mac":""}"#),
            Command::SetGatewayPreference {
                mode: "pinned".to_string(),
                pinned_mac: None,
            }
        );
        assert_eq!(
            cmd(br#"{"op":"set_gateway_preference","mode":"pinned","pinned_mac":"aa:bb"}"#),
            Command::SetGatewayPreference {
                mode: "pinned".to_string(),
                pinned_mac: Some("aa:bb".to_string()),
            }
        );
    }

    #[test]
    fn pair_keypair_requires_a_blob() {
        assert_eq!(
            reply(br#"{"op":"pair_keypair"}"#)["error"],
            "E_BLOB_REQUIRED"
        );
        assert_eq!(
            reply(br#"{"op":"pair_keypair","blob_b64":""}"#)["error"],
            "E_BLOB_REQUIRED"
        );
        assert_eq!(
            cmd(br#"{"op":"pair_keypair","blob_b64":"QUJD"}"#),
            Command::PairKeypair {
                blob_b64: "QUJD".to_string(),
                peer_device_id: None,
            }
        );
        assert_eq!(
            cmd(br#"{"op":"pair_keypair","blob_b64":"QUJD","peer_device_id":"dev-1"}"#),
            Command::PairKeypair {
                blob_b64: "QUJD".to_string(),
                peer_device_id: Some("dev-1".to_string()),
            }
        );
    }

    #[test]
    fn unpair_parses_with_no_fields() {
        assert_eq!(cmd(br#"{"op":"unpair"}"#), Command::Unpair);
    }

    #[test]
    fn an_empty_line_is_a_bad_request_not_a_panic() {
        let v = reply(b"");
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().starts_with("E_BAD_REQUEST"));
    }

    #[test]
    fn gateway_json_writes_sorted_keys_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh/gateway.json");
        write_gateway_json(&path, "pinned", Some("aa:bb:cc:dd:ee:ff")).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        // sort_keys=True with the default json.dumps separators → mode before
        // pinned_mac, with a space after each colon and comma.
        assert_eq!(
            body,
            r#"{"mode": "pinned", "pinned_mac": "aa:bb:cc:dd:ee:ff"}"#
        );
        // off mode persists a null pinned_mac.
        write_gateway_json(&path, "off", None).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, r#"{"mode": "off", "pinned_mac": null}"#);
    }
}
