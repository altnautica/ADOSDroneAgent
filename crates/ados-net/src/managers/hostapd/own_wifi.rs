//! Keeping the hotspot off the adapter that carries the node's own Wi-Fi.
//!
//! An operator may be reaching this machine over that connection, and it can be
//! gone for a moment: a router that reboots, a car that drives past. So an
//! adapter that was joined to a network, or that NetworkManager joins to one by
//! itself, is not for an automatic radio even while it is free. A radio that
//! names the adapter gets it: that is the operator's own choice.
//!
//! Where it is the only adapter that can host at all, it is lent to the hotspot
//! once its network has been gone for minutes, because the hotspot is then the
//! only way in. A lent adapter is never written into NetworkManager's
//! configuration, and goes back when its network is seen again, when nobody has
//! used the hotspot on it for a while, and when this process starts anew. None
//! of that happens under a drone that may be flying on it.

use ados_protocol::netif::ApCandidate;

use super::*;

/// The adapters (MAC addresses) that were joined to a network, one a line.
const SAVED: &str = "own-wifi";

/// How long its network has to be gone before the only adapter is lent.
const AWAY_FOR: Duration = Duration::from_secs(300);
/// How often a lent adapter looks for its network, and how often
/// NetworkManager is asked which networks it joins by itself.
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// How long an unused hotspot keeps a lent adapter. Not every adapter can look
/// for networks while it hosts one, and a hidden network is never seen.
const UNUSED_FOR: Duration = Duration::from_secs(600);

/// How patient the lending is; a test does not wait.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Patience {
    pub away_for: Duration,
    pub look_every: Duration,
    pub unused_for: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            away_for: AWAY_FOR,
            look_every: LOOK_EVERY,
            unused_for: UNUSED_FOR,
        }
    }
}

/// A Wi-Fi network NetworkManager joins by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SavedNetwork {
    /// The adapter it is tied to, by name or by address. Empty is any.
    iface: String,
    mac: String,
    ssid: String,
}

/// The adapter that is lent to the hotspot.
#[derive(Debug)]
struct Lent {
    key: String,
    /// When it was lent, or last had a client.
    used: Instant,
    looked: Instant,
}

/// What is known of the node's own Wi-Fi. Adapters go by [`key`].
#[derive(Debug, Default)]
pub(super) struct OwnWifi {
    pub(super) patience: Patience,
    joined_before: BTreeSet<String>,
    last_joined: BTreeMap<String, Instant>,
    /// Since when each adapter has been without its network.
    away_since: BTreeMap<String, Instant>,
    /// `None` until NetworkManager has answered once.
    networks: Option<Vec<SavedNetwork>>,
    asked: Option<Instant>,
    lent: Option<Lent>,
}

fn key(iface: &WirelessIface) -> String {
    iface.mac.clone().unwrap_or_else(|| iface.name.clone())
}

impl OwnWifi {
    pub(super) fn load(dir: &std::path::Path) -> Self {
        let text = std::fs::read_to_string(dir.join(SAVED)).unwrap_or_default();
        Self {
            joined_before: text.lines().map(str::to_string).collect(),
            ..Self::default()
        }
    }

    fn save(&self, dir: &std::path::Path) {
        let text: String = self
            .joined_before
            .iter()
            .map(|k| format!("{k}\n"))
            .collect();
        if let Err(error) = write_with_mode(&dir.join(SAVED), &text, 0o600) {
            warn!(%error, "own_wifi_not_saved");
        }
    }

    /// `iface` is joined to a network now.
    pub(super) fn joined(&mut self, iface: &WirelessIface, dir: &std::path::Path) {
        let key = key(iface);
        self.last_joined.insert(key.clone(), Instant::now());
        self.away_since.insert(key.clone(), Instant::now());
        if self.joined_before.insert(key) {
            self.save(dir);
        }
    }

    pub(super) fn is_lent(&self, mac: &str) -> bool {
        self.lent.as_ref().is_some_and(|l| l.key == mac)
    }

    pub(super) fn was_joined(&self, mac: &str) -> bool {
        self.joined_before.contains(mac)
    }

    /// The networks that come up on `iface` by themselves. One that is tied to
    /// no adapter does on the machine's built-in card and on an adapter it was
    /// joined on before; a dongle that never was is the hotspot's.
    fn networks_of<'a>(
        &'a self,
        iface: &'a WirelessIface,
    ) -> impl Iterator<Item = &'a SavedNetwork> {
        let anywhere = iface.usb_path.is_none() || self.joined_before.contains(&key(iface));
        self.networks.iter().flatten().filter(move |n| {
            let named = n.iface.is_empty() || n.iface == iface.name;
            let addressed = n.mac.is_empty()
                || iface
                    .mac
                    .as_ref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(&n.mac));
            let tied = !n.iface.is_empty() || !n.mac.is_empty();
            named && addressed && (tied || anywhere)
        })
    }

    fn is_own(&self, iface: &WirelessIface) -> bool {
        let key = key(iface);
        let recently = self
            .last_joined
            .get(&key)
            .is_some_and(|at| at.elapsed() < self.patience.away_for);
        recently
            || match self.networks {
                Some(_) => self.networks_of(iface).next().is_some(),
                None => self.joined_before.contains(&key),
            }
    }
}

impl HostapdManager {
    /// The candidates an automatic radio may not have. Call it after
    /// [`Self::find_clients`], which notes the ones that are joined now.
    pub(super) async fn keep_own_wifi(
        &mut self,
        candidates: &[ApCandidate],
        armed: bool,
    ) -> BTreeSet<String> {
        self.ask_for_networks().await;
        let mut kept = BTreeSet::new();
        for candidate in candidates {
            let iface = &candidate.iface;
            let key = key(iface);
            if self.clients.contains(&iface.name) {
                if self.own.is_lent(&key) {
                    self.own.lent = None;
                }
                continue;
            }
            if self.is_chosen(iface) {
                continue;
            }
            if !self.own.is_own(iface) {
                self.own.away_since.remove(&key);
                if self.own.joined_before.remove(&key) {
                    self.own.save(&self.paths.hostapd_dir);
                }
                if self.own.is_lent(&key) {
                    self.own.lent = None;
                }
                continue;
            }
            let away_since = *self
                .own
                .away_since
                .entry(key.clone())
                .or_insert_with(Instant::now);
            if self.own.is_lent(&key) {
                if armed || !self.is_wanted_back(iface).await {
                    continue;
                }
                info!(iface = %iface.name, "hotspot_gives_own_wifi_back");
                self.own.lent = None;
                self.own.away_since.insert(key, Instant::now());
            } else {
                // One a drone may be flying on, from before this process or
                // before its network was saved, stays until it has landed.
                let flying = armed && self.is_hosting(&iface.name).await;
                let only = candidates.len() == 1;
                if flying || (only && away_since.elapsed() >= self.own.patience.away_for) {
                    info!(iface = %iface.name, flying, "hotspot_borrows_own_wifi");
                    self.own.lent = Some(Lent {
                        key,
                        used: Instant::now(),
                        looked: Instant::now(),
                    });
                    continue;
                }
            }
            kept.insert(iface.name.clone());
        }
        kept
    }

    /// Nothing is lent while the hotspot is off.
    pub(super) fn return_own_wifi(&mut self) {
        self.own.lent = None;
    }

    /// Whether the hotspot runs no radio because the only adapter is kept.
    pub fn keeps_own_wifi(&self) -> bool {
        let own = |r: &plan::Row| r.serve == Err(plan::Blocked::Own);
        !self.rows.is_empty() && self.rows.iter().all(own)
    }

    /// Whether a configured radio names `iface`.
    fn is_chosen(&self, iface: &WirelessIface) -> bool {
        let radios = &self.config.settings.radios;
        radios.iter().any(|r| plan::names(r, iface))
    }

    async fn is_hosting(&self, iface: &str) -> bool {
        match handoff::hosting_unit_in(&self.paths.hostapd_dir, iface) {
            Some(unit) => self.is_unit_active(&unit).await,
            None => false,
        }
    }

    /// Whether the network of the lent `iface` is in range again, or the
    /// hotspot on it has gone unused.
    async fn is_wanted_back(&mut self, iface: &WirelessIface) -> bool {
        let patience = self.own.patience;
        let in_use = self.has_station(&iface.name).await;
        let Some(lent) = &mut self.own.lent else {
            return false;
        };
        if in_use {
            lent.used = Instant::now();
        }
        if lent.used.elapsed() >= patience.unused_for {
            return true;
        }
        if lent.looked.elapsed() < patience.look_every {
            return false;
        }
        lent.looked = Instant::now();
        let seen = self
            .runner
            .run(&["iw", "dev", &iface.name, "scan", "ap-force"], CMD_TIMEOUT)
            .await
            .stdout;
        let ssids: BTreeSet<&str> = seen
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("SSID: "))
            .collect();
        self.own
            .networks_of(iface)
            .any(|n| ssids.contains(n.ssid.as_str()))
    }

    /// Ask NetworkManager which networks it joins by itself. One that does not
    /// answer changes nothing.
    async fn ask_for_networks(&mut self) {
        let due = self
            .own
            .asked
            .is_none_or(|at| at.elapsed() >= self.own.patience.look_every);
        if !self.has_nm() || !(due || self.own.networks.is_none()) {
            return;
        }
        self.own.asked = Some(Instant::now());
        let listed = self
            .runner
            .run(
                &[
                    "nmcli",
                    "-t",
                    "-f",
                    "UUID,TYPE,AUTOCONNECT",
                    "connection",
                    "show",
                ],
                SHORT_TIMEOUT,
            )
            .await;
        if !listed.ok() {
            return;
        }
        let uuids: Vec<&str> = listed
            .stdout
            .lines()
            .filter_map(|l| l.strip_suffix(":802-11-wireless:yes"))
            .collect();
        if uuids.is_empty() {
            self.own.networks = Some(Vec::new());
            return;
        }
        let mut argv = vec![
            "nmcli",
            "-t",
            "-e",
            "no",
            "-f",
            "connection.interface-name,802-11-wireless.mac-address,802-11-wireless.ssid,802-11-wireless.mode",
            "connection",
            "show",
        ];
        for uuid in uuids {
            argv.extend(["uuid", uuid]);
        }
        let shown = self.runner.run(&argv, SHORT_TIMEOUT).await;
        if shown.ok() {
            self.own.networks = Some(parse_networks(&shown.stdout));
        }
    }
}

/// The networks in `nmcli -t connection show uuid …`, without the ones this
/// machine hosts itself.
fn parse_networks(text: &str) -> Vec<SavedNetwork> {
    let mut out: Vec<(SavedNetwork, bool)> = Vec::new();
    for (field, value) in text.lines().filter_map(|l| l.split_once(':')) {
        if field == "connection.interface-name" {
            out.push(Default::default());
        }
        let Some((network, hosted)) = out.last_mut() else {
            continue;
        };
        match field {
            "connection.interface-name" => network.iface = value.to_string(),
            "802-11-wireless.mac-address" => network.mac = value.to_string(),
            "802-11-wireless.ssid" => network.ssid = value.to_string(),
            "802-11-wireless.mode" => *hosted = !matches!(value, "" | "infrastructure"),
            _ => {}
        }
    }
    let joined = out.into_iter().filter(|(_, hosted)| !hosted);
    joined.map(|(network, _)| network).collect()
}
