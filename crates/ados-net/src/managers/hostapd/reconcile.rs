//! One pass over the whole hotspot.

use super::*;

impl HostapdManager {
    /// Bring the hotspot in line with the config, the adapters plugged in and
    /// `on`. `claimed` is the interface a client join has taken, and `armed`
    /// whether a drone may be flying on this ground station.
    ///
    /// Only what differs is touched: a radio whose config, unit and air state
    /// are right sees no command but the probes that say so.
    pub async fn tick(&mut self, on: bool, claimed: Option<&str>, armed: bool) {
        self.survey(on).await;
        let candidates = netif::ap_candidates(
            &self.adapters.ifaces,
            &self.phys,
            self.adapters.radio_iface.as_deref(),
        );
        let clients = if on {
            self.find_clients(&candidates, claimed).await
        } else {
            self.clients.clear();
            self.return_own_wifi();
            BTreeSet::new()
        };
        let own = if on {
            self.keep_own_wifi(&candidates, armed).await
        } else {
            BTreeSet::new()
        };
        self.expect_radio();
        let plan_in = |places| {
            plan::plan(
                &self.config.settings.radios,
                &plan::Inventory {
                    ifaces: &self.adapters.ifaces,
                    candidates: &candidates,
                    radio_iface: self.adapters.radio_iface.as_deref(),
                    clients: &clients,
                    own: &own,
                    known: &self.known,
                    country: &self.config.country,
                    places,
                },
            )
        };
        let rows = plan_in(self.places);
        self.rows = if self.wanted_places == self.places {
            self.change_waits = false;
            rows
        } else {
            let next = plan_in(self.wanted_places);
            self.settle_places(rows, next, on, armed).await
        };
        self.sync_nm(on).await;
        let serving: Vec<(String, plan::Serving)> = self
            .rows
            .iter()
            .filter(|_| on)
            .filter_map(|r| Some((r.want.id.clone(), r.serve.as_ref().ok()?.clone())))
            .collect();
        if serving.is_empty() {
            self.stop_all_but(&[]).await;
            self.drop_network().await;
            return;
        }
        self.ensure_passphrase();
        if self.passphrase.is_empty() {
            return;
        }
        // Both strings are interpolated raw, and a passphrase loaded from disk
        // never went through the checks a write makes.
        let ssid = self.ssid();
        if let Err(reason) = validate_ap_settings(Some(&ssid), Some(&self.passphrase), None) {
            error!(reason = %reason, "ap_config_refused_invalid_settings");
            let ids: Vec<String> = serving.into_iter().map(|(id, _)| id).collect();
            for id in ids {
                self.live.entry(id).or_default().error = Some(reason.clone());
            }
            return;
        }
        let wanted: Vec<(String, String)> = serving
            .iter()
            .map(|(id, radio)| {
                let conf =
                    render::hostapd_conf(radio, &ssid, &self.passphrase, &self.config.country);
                (id.clone(), conf)
            })
            .collect();
        // Everything that changes stops before anything starts, so two radios
        // can trade adapters.
        self.stop_all_but(&wanted).await;
        self.ensure_network().await;
        for ((id, radio), (_, conf)) in serving.iter().zip(&wanted) {
            self.serve(id, radio, conf).await;
        }
    }

    /// Stop every radio that is not running exactly one of `wanted` (id and
    /// config), and forget the config of a radio that is no longer planned.
    async fn stop_all_but(&mut self, wanted: &[(String, String)]) {
        for (id, on_disk) in handoff::configs(&self.paths.hostapd_dir) {
            let keep = wanted.iter().any(|(w, conf)| *w == id && *conf == on_disk);
            if !keep && !self.stopped.contains(&id) {
                self.systemctl("stop", &netif::hostapd_unit(&id)).await;
                self.give_back(directive_iface(&on_disk), wanted).await;
                self.live.remove(&id);
                self.stopped.insert(id.clone());
                info!(id = %id, "hotspot_radio_stopped");
            }
            if !self.rows.iter().any(|r| r.want.id == id) {
                let path = self.paths.hostapd_dir.join(format!("{id}.conf"));
                if let Err(e) = std::fs::remove_file(&path) {
                    warn!(error = %e, path = %path.display(), "hostapd_conf_remove_failed");
                }
                self.known.remove(&id);
                self.stopped.remove(&id);
            }
        }
    }

    /// Hand an interface none of `wanted` uses back to NetworkManager.
    async fn give_back(&self, iface: Option<&str>, wanted: &[(String, String)]) {
        let Some(iface) = iface else { return };
        let planned = wanted
            .iter()
            .any(|(_, conf)| directive_iface(conf) == Some(iface));
        let present = self.adapters.ifaces.iter().any(|i| i.name == iface);
        if self.has_nm() && present && !planned {
            network::hand_to_nm(self.runner.as_ref(), iface, true).await;
        }
    }

    /// Bring one radio up, or check the one that is.
    async fn serve(&mut self, id: &str, radio: &plan::Serving, conf: &str) {
        let unit = netif::hostapd_unit(id);
        let path = self.paths.hostapd_dir.join(format!("{id}.conf"));
        let written = std::fs::read_to_string(&path).ok().as_deref() == Some(conf);
        if written && self.is_unit_active(&unit).await {
            self.stopped.remove(id);
            if self.judge(id, &radio.iface).await {
                self.systemctl("restart", &unit).await;
                let live = self.live.entry(id.to_string()).or_default();
                live.started = Some(Instant::now());
                live.tx = None;
            }
            return;
        }
        if !written && write_with_mode(&path, conf, 0o600).is_err() {
            self.live.entry(id.to_string()).or_default().error =
                Some("The hotspot's settings could not be written".to_string());
            return;
        }
        if self.has_nm() {
            network::hand_to_nm(self.runner.as_ref(), &radio.iface, false).await;
        }
        // An address left on the port would answer for the bridge's network.
        self.runner
            .run(&["ip", "addr", "flush", "dev", &radio.iface], SHORT_TIMEOUT)
            .await;
        // A unit found dead after an earlier start is not coming up by itself:
        // say so, while systemd and this pass keep trying.
        let died = self.live.get(id).is_some_and(|l| l.started.is_some());
        let started = self.systemctl("start", &unit).await;
        if let Some(mac) = &radio.mac {
            self.known.insert(id.to_string(), mac.clone());
        }
        self.stopped.remove(id);
        info!(
            id,
            iface = %radio.iface,
            channel = radio.channel,
            width_mhz = radio.width_mhz,
            started,
            "hotspot_radio_starting"
        );
        self.live.insert(
            id.to_string(),
            health::Live {
                started: Some(Instant::now()),
                error: (died || !started).then(|| {
                    format!("The hotspot does not start on this adapter. See: journalctl -u {unit}")
                }),
                ..health::Live::default()
            },
        );
    }
}

fn directive_iface(conf: &str) -> Option<&str> {
    conf.lines().find_map(|l| l.strip_prefix("interface="))
}
