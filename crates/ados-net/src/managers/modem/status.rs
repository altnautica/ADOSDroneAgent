//! Modem status, usage, config, and iface queries.

use super::*;

impl ModemManager {
    /// What the modem is doing now, for the operator surfaces.
    ///
    /// Signal, technology and operator come from ModemManager on a D-Bus board
    /// and from the held-open AT port in AT fallback. A leg nothing answered for
    /// is `None`, never a default.
    pub async fn status(&self) -> ModemStatus {
        // Snapshot the fast state fields and TAKE the held-open AT port out of
        // the locked state, then DROP the guard before any slow I/O. Holding the
        // async state mutex across the serial AT round-trip (and the D-Bus
        // round-trip) would serialize enabled()/bring_up()/bring_down()/
        // configure() behind a slow or hung poll. The port is re-stored under a
        // brief re-lock below.
        let (fallback_mode, mut at_port) = {
            let mut st = self.state.lock().await;
            (st.fallback_mode, std::mem::take(&mut st.at_port))
        };

        let (present, radio) = match at_port.as_mut() {
            Some(port) => (Some(true), modem_at::status_over(port.as_mut()).await),
            None => match self.dbus.radio().await {
                Ok(Some(radio)) => (Some(true), radio),
                Ok(None) => (Some(false), ModemRadio::default()),
                Err(reason) => {
                    debug!(reason = %reason, "modem.status_unavailable");
                    (None, ModemRadio::default())
                }
            },
        };

        // Re-store the port so the next poll reuses it. If a concurrent
        // bring_down() ran while we held the port out, it set at_port = None;
        // do not clobber that teardown with our stale handle. If a concurrent
        // bring_up() re-opened a fresh port, prefer the fresh one and drop ours.
        if let Some(port) = at_port {
            let mut st = self.state.lock().await;
            if st.at_port.is_none() && st.brought_up && st.fallback_mode {
                st.at_port = Some(port);
            }
            // else: teardown or a fresh re-open won the race; our handle is
            // stale, so let it drop (closing the serial fd cleanly).
        }

        // A session this daemon did not dial still counts: ModemManager reports
        // it in the modem state.
        let connected =
            self.session_up().await || radio.state.as_deref() == Some(MODEM_STATE_CONNECTED);
        let iface = self.cellular_iface();
        let ip = match &iface {
            Some(iface) if connected => self.iface_ip4(iface).await,
            _ => None,
        };
        ModemStatus {
            mode: if fallback_mode {
                ModemMode::At
            } else {
                ModemMode::Dbus
            },
            present,
            connected: (present.is_some() || connected).then_some(connected),
            iface,
            ip,
            state: radio
                .state
                .or_else(|| connected.then(|| MODEM_STATE_CONNECTED.to_string())),
            signal_quality: radio.signal_quality,
            technology: radio.technology,
            operator: radio.operator,
        }
    }

    /// [`status`](Self::status) for a socket caller: at most one probe runs at a
    /// time and its answer is reused for [`STATUS_TTL`]. A probe that outlives
    /// [`STATUS_BOUND`] yields `None` and finishes in the background: it holds
    /// the AT port, so it is never cancelled half way.
    pub async fn status_shared(self: &Arc<Self>) -> Option<ModemStatus> {
        let manager = Arc::clone(self);
        let probe = tokio::spawn(async move {
            let mut last = manager.last_status.lock().await;
            if let Some((at, status)) = last.as_ref() {
                if at.elapsed() < STATUS_TTL {
                    return status.clone();
                }
            }
            let status = manager.status().await;
            *last = Some((Instant::now(), status.clone()));
            status
        });
        tokio::time::timeout(STATUS_BOUND, probe).await.ok()?.ok()
    }

    /// The IPv4 address on `iface`, `None` when it holds none.
    pub(super) async fn iface_ip4(&self, iface: &str) -> Option<String> {
        let out = self
            .runner
            .run(&["ip", "-4", "addr", "show", "dev", iface], IP_TIMEOUT)
            .await;
        if !out.ok() {
            return None;
        }
        crate::managers::ethernet::parse_inet(&out.stdout)
    }

    /// Update the persisted config sidecar (atomic, byte-parity write). Returns
    /// the new config as a dict, or an error when the APN is not a valid APN or the
    /// file could not be written (the settings in use then stay as they were). An empty APN clears the setting, so the
    /// carrier's APN is detected again. The written file always carries `enabled`, so
    /// saving only an APN or a cap records the switch as the off it reads as.
    /// The bring-up/down side effect is driven by the daemon, not here, to keep
    /// this lock-free of I/O on the link.
    pub async fn configure(
        &self,
        apn: Option<&str>,
        cap_gb: Option<f64>,
        enabled: Option<bool>,
    ) -> Result<Value, ModemConfigError> {
        // `Some(None)` clears the APN.
        let apn = apn.map(|a| (!a.is_empty()).then_some(a));
        if let Some(Some(a)) = apn {
            validate_apn(a).map_err(ModemConfigError::Apn)?;
        }
        let mut st = self.state.lock().await;
        let mut cfg = st.config.clone();
        let mut changed = false;
        if let Some(a) = apn {
            if cfg.apn.as_deref() != a {
                cfg.apn = a.map(str::to_string);
                changed = true;
            }
        }
        if let Some(c) = cap_gb {
            if cfg.cap_gb != Some(c) {
                cfg.cap_gb = Some(c);
                changed = true;
            }
        }
        if let Some(e) = enabled {
            if cfg.enabled != Some(e) {
                cfg.enabled = Some(e);
                changed = true;
            }
        }
        if cfg.enabled.is_none() {
            cfg.enabled = Some(false);
            changed |= self.config_path.is_file();
        }
        if changed {
            ados_protocol::sidecar::write_durable(&self.config_path, cfg.render_json().as_bytes())
                .map_err(|exc| {
                    warn!(error = %exc, "modem.config_write_failed");
                    ModemConfigError::Write(exc.to_string())
                })?;
            info!("modem.config_updated");
            st.config = cfg;
        }
        Ok(config_to_json(&st.config))
    }

    /// Re-read the persisted config sidecar into the manager's live config, so
    /// `enabled()` and the dialed APN reflect a file the REST modem write path
    /// rewrote out-of-process. Returns the freshly-loaded config. The daemon
    /// calls this each poll before reconciling the session, the same
    /// per-tick-reread contract the data-cap tracker uses for the cellular cap.
    pub async fn reload_config(&self) -> ModemConfig {
        let cfg = load_config(&self.config_path);
        let mut st = self.state.lock().await;
        st.config = cfg.clone();
        cfg
    }

    /// The configured APN for a dial, or `"auto"` when none is set (so carrier
    /// detection runs). Reads the live config.
    pub async fn configured_apn(&self) -> String {
        self.state
            .lock()
            .await
            .config
            .apn
            .clone()
            .unwrap_or_else(|| "auto".to_string())
    }

    /// Read the live SIM IMSI for carrier-APN auto-detection. Prefers the D-Bus
    /// 3GPP property; if the bus has none (D-Bus absent or no SIM) returns
    /// `None` and the AT fallback reads `AT+CIMI` itself during bring-up. Used
    /// by the daemon to pass a resolved IMSI to [`bring_up`] so `apn_for_imsi`
    /// works on the D-Bus path.
    ///
    /// [`bring_up`]: ModemManager::bring_up
    pub async fn read_imsi(&self) -> Option<String> {
        // Err (bus failure) and Ok(None) both mean "no IMSI to pass through".
        self.dbus.imsi().await.unwrap_or_default()
    }

    /// The active cellular iface, empty when there is none (so `is_up` and
    /// `iface_up` read false).
    pub(super) fn current_iface(&self) -> String {
        self.cellular_iface().unwrap_or_default()
    }

    /// The resolved cellular iface, but ONLY when it is actually present in
    /// sysfs (and not the USB-gadget tether) — `None` otherwise. This is the
    /// metering iface: the data-cap source counts bytes on it, so the data-cap
    /// throttle must shape THIS iface, not whatever the router currently routes
    /// through. Returning `None` when no modem iface exists lets the throttle
    /// consumer no-op rather than shape a wired primary by mistake.
    ///
    /// The bearer's own `Interface` wins while it is present; otherwise the
    /// interface is found by driver and bus ([`resolve_cellular_iface`]).
    pub fn cellular_iface(&self) -> Option<String> {
        let reported = self
            .bearer_iface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(iface) = reported {
            if self.net_dir.join(&iface).exists() {
                return Some(iface);
            }
        }
        resolve_cellular_iface(&self.net_dir, &self.gadget_dir)
    }

    /// Iface operstate == "up" (HW-gated liveness; reading sysfs never
    /// auto-connects the modem).
    pub(super) fn iface_up(&self) -> bool {
        let Some(iface) = self.cellular_iface() else {
            return false;
        };
        std::fs::read_to_string(self.net_dir.join(&iface).join("operstate"))
            .map(|s| s.trim() == "up")
            .unwrap_or(false)
    }
}
