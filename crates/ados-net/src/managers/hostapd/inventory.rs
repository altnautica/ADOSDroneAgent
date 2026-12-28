//! What is plugged in: the adapters, what they can do, and which of them are
//! somebody's Wi-Fi connection.

use super::*;

/// How long the kernel takes to apply a country before the channel list shows it.
const COUNTRY_SETTLE: Duration = Duration::from_millis(500);

impl HostapdManager {
    /// Look at the adapters, and ask what they can do when a different set is
    /// plugged in or a radio is not on the air. A pass with everything serving
    /// runs no command here.
    pub(super) async fn survey(&mut self, on: bool) {
        let seen = (self.scan)();
        let changed = seen.ifaces != self.adapters.ifaces;
        self.adapters = seen;
        if self.adapters.ifaces.is_empty() {
            self.phys.clear();
            return;
        }
        let up = |row: &plan::Row| self.live.get(&row.want.id).is_some_and(|l| l.up);
        let settled = !self.rows.is_empty() && self.rows.iter().all(up);
        if changed || (on && !settled) {
            if on {
                self.set_country_if_unset().await;
            }
            let out = self.runner.run(&["iw", "phy"], SHORT_TIMEOUT).await;
            if out.ok() {
                self.phys = netif::phy::parse(&out.stdout);
            } else {
                warn!(error = %out.stderr.trim(), "iw_phy_failed");
            }
        }
    }

    /// Give the machine a country when it has none. Until it does, every radio
    /// lists all of 5 GHz as listen-only, which cannot be told apart from an
    /// adapter that never may. A country that is already set is left alone: the
    /// supervisor keeps the one the flight radio needs.
    async fn set_country_if_unset(&self) {
        let out = self.runner.run(&["iw", "reg", "get"], SHORT_TIMEOUT).await;
        // The global domain comes first; adapters with their own follow it.
        let unset = out
            .stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix("country "))
            .is_some_and(|c| c.starts_with("00"));
        if out.ok() && unset {
            let country = &self.config.country;
            info!(country = %country, "hotspot_country_set");
            self.runner
                .run(&["iw", "reg", "set", country], SHORT_TIMEOUT)
                .await;
            tokio::time::sleep(COUNTRY_SETTLE).await;
        }
    }

    /// The candidates that are somebody's Wi-Fi connection: joined to a network,
    /// claimed by a join in progress, or, just after a boot, still to be left to
    /// the machine's own network manager. A radio that is on the air is not
    /// asked: it cannot be a client too.
    ///
    /// Only the first two are recorded as an active client connection.
    pub(super) async fn find_clients(
        &mut self,
        candidates: &[netif::ApCandidate],
        claimed: Option<&str>,
    ) -> BTreeSet<String> {
        let serving: BTreeSet<String> = self
            .rows
            .iter()
            .filter(|r| self.live.get(&r.want.id).is_some_and(|l| l.up))
            .filter_map(|r| Some(r.serve.as_ref().ok()?.iface.clone()))
            .collect();
        let booting = self.has_nm() && self.started.elapsed() < self.client_grace;
        let mut connected = BTreeSet::new();
        let mut waiting = BTreeSet::new();
        for candidate in candidates {
            let iface = &candidate.iface;
            let name = iface.name.as_str();
            let associated =
                claimed != Some(name) && !serving.contains(name) && self.is_associated(name).await;
            if associated {
                self.own.joined(iface, &self.paths.hostapd_dir);
            }
            if associated || claimed == Some(name) {
                connected.insert(name.to_string());
                continue;
            }
            let held_before = iface
                .mac
                .as_ref()
                .is_some_and(|m| self.held_before.contains(m));
            if booting && !held_before && !serving.contains(name) {
                waiting.insert(name.to_string());
            }
        }
        waiting.extend(connected.iter().cloned());
        self.clients = connected;
        waiting
    }

    async fn is_associated(&self, iface: &str) -> bool {
        self.runner
            .run(&["iw", "dev", iface, "link"], SHORT_TIMEOUT)
            .await
            .stdout
            .trim_start()
            .starts_with("Connected to ")
    }
}
