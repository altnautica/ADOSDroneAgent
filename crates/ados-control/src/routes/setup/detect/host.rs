//! What the kernel's trees say about this host, read under injectable roots.

use std::path::{Path, PathBuf};

/// The roots the setup probes read under.
#[derive(Debug, Clone)]
pub struct Host {
    pub dev: PathBuf,
    pub sys: PathBuf,
    pub proc: PathBuf,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            dev: PathBuf::from("/dev"),
            sys: PathBuf::from("/sys"),
            proc: PathBuf::from("/proc"),
        }
    }
}

/// A file's text, trimmed. `None` when it cannot be read.
pub fn trimmed(path: &Path) -> Option<String> {
    Some(std::fs::read_to_string(path).ok()?.trim().to_string())
}

/// The sorted entry names of a directory; empty when it cannot be read.
pub fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort_unstable();
    out
}

/// A way off this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uplink {
    Ethernet,
    UsbTether,
    Wifi,
}

impl Uplink {
    /// As a sentence names it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ethernet => "ethernet",
            Self::UsbTether => "USB tether",
            Self::Wifi => "WiFi",
        }
    }
}

/// Wired interface names, in the order they are preferred: the legacy and
/// board-device-tree names, then the PCI-slot and MAC-derived ones.
const WIRED_PREFIXES: [&str; 4] = ["eth", "end", "enp", "enx"];

impl Host {
    pub fn net_dir(&self) -> PathBuf {
        self.sys.join("class/net")
    }

    fn oper_up(&self, iface: &str) -> bool {
        trimmed(&self.net_dir().join(iface).join("operstate"))
            .is_some_and(|s| s.eq_ignore_ascii_case("up"))
    }

    /// The Wi-Fi interfaces, in name order.
    pub fn wlan_interfaces(&self) -> Vec<String> {
        let mut all = names(&self.net_dir());
        all.retain(|n| n.starts_with("wlan"));
        all
    }

    /// The wired interface in use: the first one up in preference order, else
    /// the first there is.
    pub fn wired_interface(&self) -> Option<String> {
        let all = names(&self.net_dir());
        let wired: Vec<&String> = WIRED_PREFIXES
            .iter()
            .flat_map(|p| all.iter().filter(move |n| n.starts_with(p)))
            .collect();
        wired
            .iter()
            .find(|n| self.oper_up(n))
            .or(wired.first())
            .map(|n| n.to_string())
    }

    /// Every uplink that is up now.
    pub fn uplinks(&self) -> Vec<Uplink> {
        let wired = self.wired_interface().is_some_and(|iface| {
            // Some drivers leave the carrier unreadable, so the operational
            // state answers too.
            trimmed(&self.net_dir().join(&iface).join("carrier")).as_deref() == Some("1")
                || self.oper_up(&iface)
        });
        let wifi = self.wlan_interfaces().iter().any(|n| self.oper_up(n));
        [
            wired.then_some(Uplink::Ethernet),
            self.oper_up("usb0").then_some(Uplink::UsbTether),
            wifi.then_some(Uplink::Wifi),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A host with nothing on it.
    pub fn empty() -> (tempfile::TempDir, Host) {
        let dir = tempfile::tempdir().unwrap();
        let host = Host {
            dev: dir.path().join("dev"),
            sys: dir.path().join("sys"),
            proc: dir.path().join("proc"),
        };
        for d in [&host.dev, &host.net_dir(), &host.proc] {
            std::fs::create_dir_all(d).unwrap();
        }
        (dir, host)
    }

    pub fn put(path: PathBuf, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn iface(host: &Host, name: &str, state: &str) {
        put(host.net_dir().join(name).join("operstate"), state);
    }

    #[test]
    fn the_wired_interface_in_use_is_the_one_that_is_up() {
        for (ifaces, expected) in [
            (&[][..], None),
            (&[("end1", "down\n")][..], Some("end1")),
            (&[("enp5s0", "up\n")][..], Some("enp5s0")),
            (&[("end1", "up\n"), ("eth0", "up\n")][..], Some("eth0")),
            (&[("end1", "up\n"), ("eth0", "down\n")][..], Some("end1")),
            (&[("eth1", "up\n"), ("eth0", "up\n")][..], Some("eth0")),
            (&[("wlan0", "up\n")][..], None),
        ] {
            let (_dir, host) = empty();
            for (name, state) in ifaces {
                iface(&host, name, state);
            }
            assert_eq!(host.wired_interface().as_deref(), expected, "{ifaces:?}");
        }
    }

    #[test]
    fn each_uplink_that_is_up_is_listed() {
        let (_dir, host) = empty();
        assert!(host.uplinks().is_empty());
        iface(&host, "wlan0", "down\n");
        iface(&host, "eth0", "unknown\n");
        assert!(host.uplinks().is_empty());
        put(host.net_dir().join("eth0/carrier"), "1\n");
        iface(&host, "usb0", "up\n");
        iface(&host, "wlan0", "up\n");
        let all = [Uplink::Ethernet, Uplink::UsbTether, Uplink::Wifi];
        assert_eq!(host.uplinks(), all);
    }
}
