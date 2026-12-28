//! Joining and leaving a network, taking a radio from the hotspot when needed.

use super::*;
use crate::nmcli;
use serde_json::{json, Value};
use tracing::info;

impl WifiClientManager {
    /// Join a WiFi network, taking the station radio from the hotspot when it is
    /// serving on it and the caller forces it.
    ///
    /// Every refusal names the interface it is talking about. The station is
    /// resolved by what the radio is, not by name, so an operator reading `station_locked`
    /// cannot otherwise tell which radio is held.
    pub async fn join(&mut self, ssid: &str, passphrase: Option<&str>, force: bool) -> Value {
        if ssid.is_empty() {
            return json!({"joined": false, "error": "ssid_required", "ip": null, "gateway": null});
        }
        let Some(iface) = self.interface() else {
            return json!({
                "joined": false,
                "error": "no_station_interface",
                "hint": "No WiFi interface that can join a network was found",
                "interface": null,
                "ip": null,
                "gateway": null,
            });
        };
        // Never run nmcli on the aircraft's flight radio, whatever the name.
        if self.radio_interface().as_deref() == Some(iface.as_str()) {
            return json!({
                "joined": false,
                "error": "station_is_wfb_radio",
                "interface": iface,
                "ip": null,
                "gateway": null,
            });
        }

        if !force && self.is_hosting(&iface).await {
            return json!({
                "joined": false,
                "error": "station_busy_ap_active",
                "hint": "The hotspot runs on this radio. Stop it first or force",
                "interface": iface,
                "ip": null,
                "gateway": null,
            });
        }

        if !self.acquire_lock(&iface) {
            return json!({
                "joined": false,
                "error": "station_locked",
                "interface": iface,
                "ip": null,
                "gateway": null,
            });
        }

        // Claimed before it is released, or the hotspot's loop would take the
        // radio straight back.
        self.claim_radio(&iface);
        if (self.hosting)(&iface).is_some() {
            info!(ssid = ssid, interface = %iface, "taking_hotspot_radio_for_client");
            hostapd::release_radio(self.runner.as_ref(), &iface).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        // Keep the passphrase OUT of argv: a cleartext `password <pw>` argument
        // would be visible in /proc/<pid>/cmdline to any local user for the life
        // of the nmcli call. Instead, run nmcli in interactive-secret mode
        // (`--ask`) which prompts for the secret and reads it from stdin, and
        // feed the passphrase on stdin. With no secret needed (open network)
        // the argv is unchanged and no stdin is sent.
        let out = match passphrase.filter(|p| !p.is_empty()) {
            Some(pw) => {
                let cmd: Vec<&str> = vec![
                    "nmcli", "--ask", "device", "wifi", "connect", ssid, "ifname", &iface,
                ];
                // nmcli --ask reads the WiFi secret as a line from stdin; the
                // trailing newline terminates the prompt response.
                let mut secret = pw.as_bytes().to_vec();
                secret.push(b'\n');
                let res = self
                    .runner
                    .run_with_stdin(&cmd, &secret, CONNECT_TIMEOUT)
                    .await;
                // Zeroize our copy of the secret promptly.
                secret.fill(0);
                res
            }
            None => {
                let cmd: Vec<&str> =
                    vec!["nmcli", "device", "wifi", "connect", ssid, "ifname", &iface];
                self.runner.run(&cmd, CONNECT_TIMEOUT).await
            }
        };
        if !out.ok() {
            warn!(ssid = ssid, "wifi_join_failed");
            self.unclaim_radio();
            self.release_lock();
            return json!({
                "joined": false,
                "error": err_or(&out.stderr, "nmcli_failed"),
                "ip": null,
                "gateway": null,
            });
        }

        // Force power-save off so the radio never parks and drops the uplink.
        // Resolve the real active connection name on this iface first, because
        // NetworkManager may auto-name the connection differently from the SSID
        // (so `connection modify <ssid>` would warn-and-no-op). Fall back to the
        // SSID when no active connection is reported.
        let conn = self
            .active_connection_name(&iface)
            .await
            .unwrap_or_else(|| ssid.to_string());
        self.disable_powersave(&iface, &conn).await;

        tokio::time::sleep(Duration::from_secs(2)).await;
        let st = self.status().await;
        let mut data = self.load_client_config();
        data.last_ssid = Some(ssid.to_string());
        self.save_client_config(&data);

        // Join succeeded. The lock stays held (we own the radio in STA mode);
        // it is released by leave().
        json!({
            "joined": true,
            "error": null,
            "ip": st.get("ip").cloned().unwrap_or(Value::Null),
            "gateway": st.get("gateway").cloned().unwrap_or(Value::Null),
        })
    }

    /// Resolve the NetworkManager connection name currently active on this
    /// iface (`nmcli -t -f NAME,DEVICE connection show --active`). Returns the
    /// first row whose DEVICE matches the managed interface. `None` when no
    /// active connection is bound to the iface (or the query failed).
    async fn active_connection_name(&self, iface: &str) -> Option<String> {
        let out = self
            .runner
            .run(
                &[
                    "nmcli",
                    "-t",
                    "-f",
                    "NAME,DEVICE",
                    "connection",
                    "show",
                    "--active",
                ],
                STATUS_TIMEOUT,
            )
            .await;
        if !out.ok() {
            return None;
        }
        for row in nmcli::parse_terse(&out.stdout, 2) {
            if row[1].trim() == iface {
                let name = row[0].trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
        None
    }

    async fn disable_powersave(&self, iface: &str, connection: &str) {
        let nm = self
            .runner
            .run(
                &[
                    "nmcli",
                    "connection",
                    "modify",
                    connection,
                    "802-11-wireless.powersave",
                    "2",
                ],
                RUN_TIMEOUT,
            )
            .await;
        if !nm.ok() {
            warn!(connection = connection, "wifi_powersave_nmcli_failed");
        }
        let iw = self
            .runner
            .run(
                &["iw", "dev", iface, "set", "power_save", "off"],
                RUN_TIMEOUT,
            )
            .await;
        if !iw.ok() {
            warn!(interface = %iface, "wifi_powersave_iw_failed");
        }
    }

    /// Disconnect the current WiFi client connection, give the radio back and
    /// release the station lock. The radio goes back even when no client link is
    /// active any more (the joined network went away), so a node with one radio
    /// is never left with neither uplink nor hotspot.
    ///
    /// `Err` when the link would not come down: the station is still joined, so
    /// it keeps the lock and the radio for the next attempt.
    pub async fn leave(&mut self) -> Result<Value, String> {
        let st = self.status().await;
        let prev_ssid = st.get("ssid").and_then(|v| v.as_str()).map(str::to_string);

        if let Some(prev) = prev_ssid.as_deref() {
            let down = self
                .runner
                .run(&["nmcli", "connection", "down", prev], SYSTEMCTL_TIMEOUT)
                .await;
            if !down.ok() {
                // Fallback: disconnect the device.
                let iface = self.interface().unwrap_or_default();
                let off = self
                    .runner
                    .run(
                        &["nmcli", "device", "disconnect", &iface],
                        SYSTEMCTL_TIMEOUT,
                    )
                    .await;
                if !off.ok() {
                    warn!(ssid = prev, "wifi_leave_failed");
                    return Err(err_or(&off.stderr, "nmcli_failed"));
                }
            }
        }

        self.unclaim_radio();
        self.release_lock();

        Ok(json!({"left": prev_ssid.is_some(), "previous_ssid": prev_ssid}))
    }
}
