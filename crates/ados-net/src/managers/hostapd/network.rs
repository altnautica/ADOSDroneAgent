//! What the radios share: the bridge with the station's address, the DHCP
//! server on it, and telling NetworkManager to keep its hands off.

use std::path::Path;

use super::*;

const BRIDGE: &str = netif::HOTSPOT_BRIDGE;
const DHCP_RANGE: &str = "192.168.4.10,192.168.4.100,12h";
/// The hotspot's own NetworkManager drop-in.
const NM_DROPIN: &str = "90-ados-hotspot.conf";

/// The dnsmasq config. With the uplink shared it answers names from the
/// system's own resolver file and says so to its clients. Without, there is no
/// internet to resolve for: it serves addresses only and offers no DNS server,
/// because a client given one that never answers stalls on every lookup.
pub(super) fn render_dnsmasq(share_uplink: bool) -> String {
    let dns: &[&str] = if share_uplink {
        &["dhcp-option=6,192.168.4.1", "domain-needed", "bogus-priv"]
    } else {
        &["dhcp-option=6", "port=0"]
    };
    let leases = ados_protocol::paths::run_path("dnsmasq-gs.leases");
    let mut lines = vec![
        "# ADOS hotspot DHCP. Written by the network daemon.".to_string(),
        format!("interface={BRIDGE}"),
        // Follows the bridge when it is taken down and made again.
        "bind-dynamic".to_string(),
        "except-interface=lo".to_string(),
        format!("dhcp-range={DHCP_RANGE}"),
        // The only DHCP server here: a client that still holds an address from
        // before a reboot is answered at once instead of ignored.
        "dhcp-authoritative".to_string(),
        format!("dhcp-option=3,{AP_ADDR}"),
        // Its own file: the tether DHCP server runs beside this one, and
        // both would default to the same path.
        format!("dhcp-leasefile={}", leases.display()),
    ];
    lines.extend(dns.iter().map(|l| l.to_string()));
    lines.push(String::new());
    lines.join("\n")
}

/// The NetworkManager drop-in that keeps it off the bridge and off `adapters`
/// (MAC addresses). A device section, because the more common
/// `unmanaged-devices` list is replaced, not added to, by any other file that
/// sets it.
pub(super) fn render_nm(adapters: &BTreeSet<String>) -> String {
    let mut devices = vec![format!("interface-name:{BRIDGE}")];
    devices.extend(adapters.iter().map(|mac| format!("mac:{mac}")));
    format!(
        "# ADOS hotspot. Written by the network daemon.\n\
         [device-ados-hotspot]\n\
         match-device={}\n\
         managed=0\n",
        devices.join(";")
    )
}

/// The adapters the drop-in in `dir` keeps NetworkManager off.
pub(super) fn nm_held(dir: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(dir.join(NM_DROPIN))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("match-device="))
        .flat_map(|l| l.split(';'))
        .filter_map(|d| d.strip_prefix("mac:"))
        .map(str::to_string)
        .collect()
}

/// Tell the running NetworkManager whether `iface` is its to manage. The
/// drop-in covers the next boot; a device it already knows needs saying.
pub(super) async fn hand_to_nm(runner: &dyn CmdRunner, iface: &str, managed: bool) {
    let verdict = if managed { "yes" } else { "no" };
    let out = runner
        .run(
            &["nmcli", "device", "set", iface, "managed", verdict],
            SHORT_TIMEOUT,
        )
        .await;
    if !out.ok() {
        tracing::debug!(iface, managed, "nm_device_set_failed");
    }
}

/// The bridge's own MAC address: fixed per node and locally administered. A
/// bridge without one takes an address from its ports, so it would change, and
/// every client's ARP entry with it, when a dongle is pulled.
pub(super) fn bridge_mac(device_id: &str) -> String {
    // FNV-1a: the address has to be the same in every build.
    let hash = device_id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let b = hash.to_be_bytes();
    format!(
        "02:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        b[3], b[4], b[5], b[6], b[7]
    )
}

impl HostapdManager {
    /// Whether NetworkManager runs this machine's networks.
    pub(super) fn has_nm(&self) -> bool {
        self.paths.nm_conf_dir.is_dir()
    }

    /// Keep NetworkManager off the hotspot's adapters: the ones serving, and the
    /// ones that are unplugged but expected back, so a returning dongle is not
    /// joined to a saved network first. An adapter in use as a client, and every
    /// adapter while the hotspot is off, is left to it. So is one that is only
    /// lent: a reboot must find the machine's own Wi-Fi as it was.
    pub(super) async fn sync_nm(&self, on: bool) {
        if !self.has_nm() {
            return;
        }
        let path = self.paths.nm_conf_dir.join(NM_DROPIN);
        let adapters: BTreeSet<String> = self
            .rows
            .iter()
            .filter_map(|row| match &row.serve {
                Ok(serving) => serving.mac.clone().filter(|m| !self.own.is_lent(m)),
                Err(plan::Blocked::Missing { .. }) => self
                    .known
                    .get(&row.want.id)
                    .filter(|m| !self.own.was_joined(m))
                    .cloned(),
                Err(_) => None,
            })
            .collect();
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        let want = if on {
            render_nm(&adapters)
        } else {
            String::new()
        };
        if on_disk == want {
            return;
        }
        let written = if on {
            write_with_mode(&path, &want, 0o644)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(e) = written {
            warn!(error = %e, path = %path.display(), "nm_dropin_update_failed");
            return;
        }
        self.runner
            .run(&["nmcli", "general", "reload", "conf"], SHORT_TIMEOUT)
            .await;
    }

    /// Bring the bridge and the DHCP server up, touching only what is not.
    pub(super) async fn ensure_network(&mut self) {
        let shown = self
            .runner
            .run(
                &["ip", "-4", "-o", "addr", "show", "dev", BRIDGE],
                SHORT_TIMEOUT,
            )
            .await;
        if !shown.stdout.contains(AP_CIDR) {
            let mac = bridge_mac(&self.device_id);
            // Refused when the bridge exists, which is as good.
            self.runner
                .run(
                    &[
                        "ip",
                        "link",
                        "add",
                        "name",
                        BRIDGE,
                        "address",
                        &mac,
                        "type",
                        "bridge",
                        "stp_state",
                        "0",
                        "forward_delay",
                        "0",
                    ],
                    SHORT_TIMEOUT,
                )
                .await;
            for args in [
                &["ip", "addr", "replace", AP_CIDR, "dev", BRIDGE][..],
                &["ip", "link", "set", BRIDGE, "up"][..],
            ] {
                let out = self.runner.run(args, SHORT_TIMEOUT).await;
                if !out.ok() {
                    warn!(error = %out.stderr.trim(), ?args, "hotspot_bridge_setup_failed");
                }
            }
        }
        let conf = render_dnsmasq(self.config.share_uplink);
        let changed = std::fs::read_to_string(&self.paths.dnsmasq_conf)
            .ok()
            .as_deref()
            != Some(&conf);
        if changed && write_with_mode(&self.paths.dnsmasq_conf, &conf, 0o644).is_err() {
            return;
        }
        if changed {
            self.systemctl("restart", DNSMASQ_UNIT).await;
        } else if !self.is_unit_active(DNSMASQ_UNIT).await {
            self.systemctl("start", DNSMASQ_UNIT).await;
        }
        self.network_up = Some(true);
    }

    /// Take both down: with no radio serving, the station's address must not
    /// linger as if somebody could reach it.
    pub(super) async fn drop_network(&mut self) {
        if self.network_up == Some(false) {
            return;
        }
        self.systemctl("stop", DNSMASQ_UNIT).await;
        // systemd keeps a unit's last failure until it is reset, so a hotspot
        // turned off would otherwise still show a failed unit.
        self.runner
            .run(&["systemctl", "reset-failed", DNSMASQ_UNIT], SHORT_TIMEOUT)
            .await;
        self.runner
            .run(&["ip", "link", "del", BRIDGE], SHORT_TIMEOUT)
            .await;
        self.network_up = Some(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dhcp_offers_a_dns_server_only_when_it_can_resolve() {
        let shared = render_dnsmasq(true);
        assert!(shared.contains("\ndhcp-option=6,192.168.4.1\n"));
        assert!(!shared.contains("port=0"));
        assert!(
            !shared.contains("no-resolv") && !shared.contains("resolv-file"),
            "names are answered from the system's resolver file"
        );
        let alone = render_dnsmasq(false);
        assert!(alone.contains("\nport=0\n"));
        assert!(
            alone.contains("\ndhcp-option=6\n"),
            "an empty option tells dnsmasq not to offer itself"
        );
        for conf in [shared, alone] {
            assert!(conf.contains("\ninterface=br-ados\n"));
            assert!(conf.contains("\ndhcp-option=3,192.168.4.1\n"));
            assert!(conf.ends_with('\n') && !conf.ends_with("\n\n"));
        }
    }

    #[test]
    fn the_networkmanager_drop_in_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let held: BTreeSet<String> = ["00:c0:ca:00:00:01", "00:c0:ca:00:00:02"]
            .map(str::to_string)
            .into();
        let body = render_nm(&held);
        assert!(body.contains(
            "match-device=interface-name:br-ados;mac:00:c0:ca:00:00:01;mac:00:c0:ca:00:00:02\n"
        ));
        std::fs::write(dir.path().join(NM_DROPIN), body).unwrap();
        assert_eq!(nm_held(dir.path()), held);
        assert!(nm_held(Path::new("/nonexistent")).is_empty());
    }

    #[test]
    fn the_bridge_address_is_stable_and_locally_administered() {
        let mac = bridge_mac("gs-0001");
        assert_eq!(mac, bridge_mac("gs-0001"));
        assert_ne!(mac, bridge_mac("gs-0002"));
        assert!(mac.starts_with("02:") && mac.len() == 17, "{mac}");
    }
}
