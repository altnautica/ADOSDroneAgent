//! A stand-in for the machine the hotspot runs on: adapters that can be plugged
//! in and pulled, and the `systemctl`, `iw`, `ip` and `nmcli` that act on them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::netif::WirelessIface;
use async_trait::async_trait;
use parking_lot::Mutex;

use super::own_wifi::Patience;
use super::{handoff, Adapters, HostapdManager, HotspotConfig, HotspotPaths};
use crate::cmd::{CmdOut, CmdRunner};

const MT7921U: &str = include_str!("../../../../ados-protocol/tests/fixtures/iw-phy/mt7921u.txt");
const AX101: &str = include_str!("../../../../ados-protocol/tests/fixtures/iw-phy/ax101.txt");
const BCM43455: &str = include_str!("../../../../ados-protocol/tests/fixtures/iw-phy/bcm43455.txt");
const RTL8812EU: &str =
    include_str!("../../../../ados-protocol/tests/fixtures/iw-phy/rtl8812eu.txt");

fn phy_listing(driver: &str) -> &'static str {
    match driver {
        "mt7921u" => MT7921U,
        "iwlwifi" => AX101,
        "brcmfmac" => BCM43455,
        "rtl88x2eu" => RTL8812EU,
        other => panic!("no iw phy listing for {other}"),
    }
}

fn adapter(name: &str, driver: &str, n: u8, usb_path: Option<&str>) -> WirelessIface {
    WirelessIface {
        name: name.into(),
        driver: driver.into(),
        phy: Some(format!("phy{n}")),
        mac: Some(format!("00:c0:ca:00:00:{n:02x}")),
        usb_path: usb_path.map(str::to_string),
        usb_id: None,
    }
}

/// A hotspot dongle in USB port `1-<port>`, with an address made from it.
pub(crate) fn dongle(name: &str, port: u8) -> WirelessIface {
    adapter(name, "mt7921u", port, Some(&format!("1-{port}")))
}

/// The dongle's address.
pub(crate) fn mac(port: u8) -> String {
    format!("00:c0:ca:00:00:{port:02x}")
}

pub(crate) fn intel(name: &str) -> WirelessIface {
    adapter(name, "iwlwifi", 40, None)
}

pub(crate) fn onboard(name: &str) -> WirelessIface {
    adapter(name, "brcmfmac", 41, None)
}

pub(crate) fn flight_radio(name: &str) -> WirelessIface {
    adapter(name, "rtl88x2eu", 42, Some("1-9"))
}

impl HostapdManager {
    /// Wait for the node's own network as a real one does.
    pub(crate) fn be_patient(&mut self) {
        self.own.patience = Patience::default();
    }
}

#[derive(Default)]
struct State {
    adapters: Vec<WirelessIface>,
    active: BTreeSet<String>,
    /// Interfaces on which hostapd runs and nothing goes on the air.
    wedged: BTreeSet<String>,
    /// Interfaces joined to a network as a client.
    joined: BTreeSet<String>,
    /// The networks NetworkManager joins by itself: the interface each is tied
    /// to, or nothing, and its name.
    networks: Vec<(String, String)>,
    /// The names of the networks in range.
    in_range: Vec<String>,
    stations: BTreeMap<String, usize>,
    bridge_up: bool,
    country: String,
    calls: Vec<String>,
}

pub(crate) struct FakeHost {
    dir: tempfile::TempDir,
    state: Mutex<State>,
}

impl FakeHost {
    pub(crate) fn new(adapters: Vec<WirelessIface>) -> Arc<Self> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("nm")).unwrap();
        Arc::new(Self {
            dir,
            state: Mutex::new(State {
                adapters,
                country: "US".into(),
                ..State::default()
            }),
        })
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn manager_with_grace(self: &Arc<Self>, grace: Duration) -> HostapdManager {
        let paths = HotspotPaths {
            hostapd_dir: self.path("hostapd"),
            dnsmasq_conf: self.path("dnsmasq-gs.conf"),
            passphrase: self.path("ap-passphrase"),
            nm_conf_dir: self.path("nm"),
            sysfs_net: self.path("net"),
        };
        let host = Arc::clone(self);
        let scan = Box::new(move || {
            let ifaces = host.state.lock().adapters.clone();
            Adapters {
                flight_radio: ifaces.iter().any(|i| i.is_flight_radio(None)),
                ifaces,
                radio_iface: None,
            }
        });
        let mut m = HostapdManager::with_parts("58c27faf", self.clone(), paths, scan, grace);
        m.own.patience = Patience {
            away_for: Duration::ZERO,
            look_every: Duration::ZERO,
            unused_for: Duration::from_secs(3600),
        };
        m
    }

    /// A manager as a freshly started daemon has it, on `yaml` as its
    /// `network.hotspot`.
    pub(crate) fn manager(self: &Arc<Self>, hotspot: serde_json::Value) -> HostapdManager {
        let mut m = self.manager_with_grace(Duration::ZERO);
        m.configure(config(hotspot));
        m
    }

    pub(crate) fn plug(&self, adapter: WirelessIface) {
        self.state.lock().adapters.push(adapter);
    }

    /// Pull an adapter out. hostapd keeps running, as it does.
    pub(crate) fn unplug(&self, name: &str) {
        self.state.lock().adapters.retain(|a| a.name != name);
    }

    pub(crate) fn join(&self, iface: &str, joined: bool) {
        let mut s = self.state.lock();
        if joined {
            s.joined.insert(iface.into());
        } else {
            s.joined.remove(iface);
        }
    }

    /// Save a network NetworkManager joins by itself, tied to `iface` unless
    /// that is empty.
    pub(crate) fn save_network(&self, iface: &str, ssid: &str) {
        let network = (iface.to_string(), ssid.to_string());
        self.state.lock().networks.push(network);
    }

    pub(crate) fn forget_networks(&self) {
        self.state.lock().networks.clear();
    }

    pub(crate) fn set_in_range(&self, ssids: &[&str]) {
        self.state.lock().in_range = ssids.iter().map(|s| s.to_string()).collect();
    }

    pub(crate) fn wedge(&self, iface: &str, wedged: bool) {
        let mut s = self.state.lock();
        if wedged {
            s.wedged.insert(iface.into());
        } else {
            s.wedged.remove(iface);
        }
    }

    pub(crate) fn kill(&self, unit: &str) {
        self.state.lock().active.remove(unit);
    }

    pub(crate) fn set_stations(&self, iface: &str, count: usize) {
        self.state.lock().stations.insert(iface.into(), count);
    }

    pub(crate) fn set_country(&self, country: &str) {
        self.state.lock().country = country.into();
    }

    pub(crate) fn active(&self) -> Vec<String> {
        self.state.lock().active.iter().cloned().collect()
    }

    pub(crate) fn bridge_up(&self) -> bool {
        self.state.lock().bridge_up
    }

    /// The commands since the last call that change something.
    pub(crate) fn changes(&self) -> Vec<String> {
        const LOOKS: [&str; 7] = [
            "nmcli -t",
            "iw phy",
            "iw reg get",
            "iw dev",
            "systemctl is-active",
            "ip -4 -o addr show",
            "systemctl reset-failed",
        ];
        std::mem::take(&mut self.state.lock().calls)
            .into_iter()
            .filter(|c| !LOOKS.iter().any(|l| c.starts_with(l)))
            .collect()
    }

    pub(crate) fn conf(&self, id: &str) -> String {
        std::fs::read_to_string(self.path("hostapd").join(format!("{id}.conf"))).unwrap_or_default()
    }

    /// Whether hostapd serves `iface`: its unit runs, the adapter is there and
    /// nothing is wrong with it.
    fn on_air(&self, s: &State, iface: &str) -> bool {
        s.adapters.iter().any(|a| a.name == iface)
            && !s.wedged.contains(iface)
            && handoff::hosting_unit_in(&self.path("hostapd"), iface)
                .is_some_and(|unit| s.active.contains(&unit))
    }

    fn handle(&self, argv: &[&str]) -> CmdOut {
        let mut s = self.state.lock();
        s.calls.push(argv.join(" "));
        let ok = |stdout: String| CmdOut {
            rc: 0,
            stdout,
            stderr: String::new(),
        };
        match argv {
            ["iw", "phy"] => ok(s
                .adapters
                .iter()
                .map(|a| {
                    let listing = phy_listing(&a.driver);
                    let (_, body) = listing.split_once('\n').unwrap();
                    let body = if s.country == "00" {
                        body.replace("(20.0 dBm)\n", "(20.0 dBm) (no IR)\n")
                    } else {
                        body.to_string()
                    };
                    format!("Wiphy {}\n{body}", a.phy.as_deref().unwrap())
                })
                .collect()),
            ["iw", "reg", "get"] => ok(format!(
                "global\ncountry {}: DFS-FCC\n\nphy#0 (self-managed)\ncountry 00: DFS-UNSET\n",
                s.country
            )),
            ["iw", "reg", "set", country] => {
                s.country = country.to_string();
                ok(String::new())
            }
            ["iw", "dev", iface, "link"] => ok(if s.joined.contains(*iface) {
                format!("Connected to aa:bb:cc:00:00:01 (on {iface})\n\tSSID: Home\n")
            } else {
                "Not connected.\n".into()
            }),
            ["iw", "dev", _, "scan", "ap-force"] => ok(s
                .in_range
                .iter()
                .map(|ssid| format!("BSS aa:bb:cc:00:00:01(on wlan0)\n\tSSID: {ssid}\n"))
                .collect()),
            ["nmcli", "-t", "-f", _, "connection", "show"] => ok((0..s.networks.len())
                .map(|n| format!("net-{n}:802-11-wireless:yes\n"))
                .chain(["cable:802-3-ethernet:yes\nby-hand:802-11-wireless:no\n".into()])
                .collect()),
            ["nmcli", "-t", "-e", "no", ..] => ok(argv
                .iter()
                .filter_map(|a| a.strip_prefix("net-")?.parse::<usize>().ok())
                .map(|n| {
                    let (iface, ssid) = &s.networks[n];
                    format!(
                        "connection.interface-name:{iface}\n802-11-wireless.mac-address:\n\
                         802-11-wireless.ssid:{ssid}\n802-11-wireless.mode:infrastructure\n"
                    )
                })
                .collect()),
            ["iw", "dev", iface, "info"] => {
                if !s.adapters.iter().any(|a| a.name == *iface) {
                    return CmdOut::failed(237, "command failed: No such device (-19)");
                }
                let conf = handoff::configs(&self.path("hostapd"))
                    .into_iter()
                    .find(|(_, body)| body.contains(&format!("interface={iface}\n")))
                    .map(|(_, body)| body)
                    .unwrap_or_default();
                let channel = conf
                    .lines()
                    .find_map(|l| l.strip_prefix("channel="))
                    .unwrap_or_default();
                ok(if self.on_air(&s, iface) {
                    format!(
                        "Interface {iface}\n\ttype AP\n\tchannel {channel} (5180 MHz), width: 80 MHz\n"
                    )
                } else {
                    format!("Interface {iface}\n\ttype managed\n")
                })
            }
            ["iw", "dev", iface, "station", "dump"] => {
                let count = s.stations.get(*iface).copied().unwrap_or(0);
                ok((0..count)
                    .map(|n| format!("Station 02:00:00:00:00:{n:02x} (on {iface})\n"))
                    .collect())
            }
            ["systemctl", "is-active", unit] => {
                if s.active.contains(*unit) {
                    ok("active\n".into())
                } else {
                    CmdOut {
                        rc: 3,
                        stdout: "inactive\n".into(),
                        stderr: String::new(),
                    }
                }
            }
            ["systemctl", "start" | "restart", unit] => {
                s.active.insert(unit.to_string());
                ok(String::new())
            }
            ["systemctl", "stop", unit] => {
                s.active.remove(*unit);
                ok(String::new())
            }
            ["ip", "-4", "-o", "addr", "show", ..] => ok(if s.bridge_up {
                "7: br-ados    inet 192.168.4.1/24 scope global br-ados\n".into()
            } else {
                String::new()
            }),
            ["ip", "addr", "replace", ..] => {
                s.bridge_up = true;
                ok(String::new())
            }
            ["ip", "link", "del", ..] => {
                s.bridge_up = false;
                ok(String::new())
            }
            _ => ok(String::new()),
        }
    }
}

/// `network.hotspot` as JSON, with the passphrase and country the tests expect.
pub(crate) fn config(hotspot: serde_json::Value) -> HotspotConfig {
    let mut settings = serde_json::json!({"ssid": "", "password": "altnautica", "radios": []});
    for (key, value) in hotspot.as_object().unwrap() {
        settings[key] = value.clone();
    }
    HotspotConfig {
        settings: serde_json::from_value(settings).unwrap(),
        ..HotspotConfig::default()
    }
}

#[async_trait]
impl CmdRunner for FakeHost {
    async fn run(&self, argv: &[&str], _timeout: Duration) -> CmdOut {
        self.handle(argv)
    }
}

/// Seed a fake `/sys/class/net/<iface>/statistics/tx_packets`.
pub(crate) fn seed_tx(net: &Path, iface: &str, packets: u64) {
    let dir = net.join(iface).join("statistics");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tx_packets"), format!("{packets}\n")).unwrap();
}
