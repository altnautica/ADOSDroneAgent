//! Applying validated commands to the live managers.

use super::*;

/// Apply a Wi-Fi-client command, or hand a non-Wi-Fi command back unapplied.
pub(super) async fn apply_wifi(
    cmd: Command,
    wifi: &Mutex<WifiClientManager>,
) -> Result<Value, Command> {
    Ok(match cmd {
        Command::Join {
            ssid,
            passphrase,
            force,
        } => with_ok(
            wifi.lock()
                .await
                .join(&ssid, passphrase.as_deref(), force)
                .await,
        ),
        Command::Forget { name } => with_ok(wifi.lock().await.forget(&name).await),
        Command::Leave => match wifi.lock().await.leave().await {
            Ok(left) => with_ok(left),
            Err(error) => json!({"ok": false, "error": error}),
        },
        Command::Status => {
            let mut st: Map<String, Value> = wifi.lock().await.status().await;
            st.insert("ok".to_string(), json!(true));
            Value::Object(st)
        }
        Command::Autoconnect { name, enabled } => {
            with_ok(wifi.lock().await.set_autoconnect(&name, enabled).await)
        }
        // The manager stays locked for the scan so it cannot overlap a join.
        Command::Scan => match wifi.lock().await.scan().await {
            Ok(networks) => json!({"ok": true, "networks": networks}),
            Err(error) => json!({"ok": false, "error": error}),
        },
        other => return Err(other),
    })
}

/// Apply a validated command to the live managers. The `ok` flag is derived from
/// the manager's own result so the REST forward client can branch on it: a
/// manager result object replies `ok:true` (its own success field carries the
/// outcome the REST layer inspects); only a non-object manager result yields
/// `ok:false`.
pub(super) async fn apply(cmd: Command, state: &CmdState) -> Value {
    let cmd = match apply_wifi(cmd, &state.wifi).await {
        Ok(v) => return v,
        Err(other) => other,
    };
    match cmd {
        // The settings are in the config file when the op arrives: that write is
        // the REST layer's job, not the daemon's.
        Command::ApConfig { passphrase } => {
            match state.hotspot.apply(passphrase.as_deref()).await {
                Ok(()) => json!({"ok": true}),
                Err(error) => json!({"ok": false, "error": error}),
            }
        }
        Command::EthStatic { ip, gateway, dns } => {
            let res = state.ethernet.configure_static(&ip, &gateway, &dns).await;
            apply_eth_result(state, res).await
        }
        Command::EthDhcp => {
            let res = state.ethernet.configure_dhcp().await;
            apply_eth_result(state, res).await
        }
        Command::ModemConfig {
            apn,
            cap_gb,
            enabled,
        } => match state.modem.configure(apn.as_deref(), cap_gb, enabled).await {
            Ok(res) => with_ok(res),
            Err(error) => json!({"ok": false, "error": error.to_string()}),
        },
        Command::ModemStatus => json!({
            "ok": true,
            "modem": state.modem.status_shared().await,
            "usage": state.data_cap.lock().await.get_usage(),
        }),
        Command::ShareUplink { enabled } => {
            let iface = state.router.active_iface().await;
            with_ok(
                state
                    .firewall
                    .set_share_uplink(enabled, iface.as_deref())
                    .await,
            )
        }
        Command::Join { .. }
        | Command::Forget { .. }
        | Command::Leave
        | Command::Status
        | Command::Scan
        | Command::Autoconnect { .. } => unreachable!("Wi-Fi-client ops are applied above"),
    }
}

/// Branch an Ethernet apply result, mirroring the Python ethernet PUT tail: a
/// result with `ok:false` is the apply-failed case (the REST layer maps it to the
/// FastAPI 500 with `E_ETHERNET_NO_CONNECTION` vs `E_ETHERNET_APPLY_FAILED` keyed
/// on the `error` string, carrying the `hint`); otherwise the route returns the
/// manager's `config()` view. The transport `ok` is stamped onto the carried
/// payload either way so the REST layer inspects the manager's `error`/`hint`
/// (apply-failed) or the config view (success).
async fn apply_eth_result(state: &CmdState, result: Value) -> Value {
    let failed = matches!(result.get("ok"), Some(Value::Bool(false)));
    if failed {
        // Carry the manager's error + hint to the REST layer as an apply failure.
        // The reply stays ok:true at the transport layer (the apply ran; the
        // manager reports its own failure in `error`), matching the WiFi ops where
        // a processed-but-failed result is still a transport success.
        let error = result
            .get("error")
            .cloned()
            .unwrap_or_else(|| Value::String("ethernet_apply_failed".to_string()));
        let hint = result.get("hint").cloned().unwrap_or(Value::Null);
        return json!({"ok": true, "applied": false, "error": error, "hint": hint});
    }
    // Success: return the live config() view the Python route returns.
    let mut cfg = state.ethernet.config().await;
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert("ok".to_string(), json!(true));
    }
    cfg
}

/// Stamp `ok:true` onto a processed manager result object. A processed command
/// always replies `ok:true` — its own success field (`joined`/`forgot`/`left`/
/// `autoconnect`) carries whether the action succeeded, which the REST layer
/// inspects (a failed join is a normal result with a 409/error path, NOT a
/// transport error). Only a parse/encode failure or a non-object manager result
/// yields `ok:false`.
pub(super) fn with_ok(mut v: Value) -> Value {
    if let Some(obj) = v.as_object_mut() {
        obj.insert("ok".to_string(), json!(true));
        v
    } else {
        json!({"ok": false, "error": "E_BAD_MANAGER_RESULT"})
    }
}
