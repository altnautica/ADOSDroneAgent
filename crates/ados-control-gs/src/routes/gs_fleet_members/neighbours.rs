//! Which station holds a hotspot address: the kernel's neighbour table first,
//! which follows a drone the moment it answers, then the DHCP server's leases.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::Path;

/// The kernel's neighbour table.
pub const ARP_TABLE: &str = "/proc/net/arp";
/// The hotspot DHCP server's lease file, under the run directory.
pub const LEASES_FILE: &str = "dnsmasq-gs.leases";

/// The complete rows of the kernel table: `IP, HW type, Flags, HW address, …`.
/// A row the kernel is still resolving holds a zero address.
fn parse_arp(text: &str) -> impl Iterator<Item = (Ipv4Addr, String)> + '_ {
    text.lines().skip(1).filter_map(|line| {
        let mut columns = line.split_whitespace();
        let ip = columns.next()?.parse().ok()?;
        let mac = columns.nth(2)?.to_ascii_lowercase();
        (mac != "00:00:00:00:00:00").then_some((ip, mac))
    })
}

/// The rows of the lease file: `expiry, MAC, IP, name, client id`.
fn parse_leases(text: &str) -> impl Iterator<Item = (Ipv4Addr, String)> + '_ {
    text.lines().filter_map(|line| {
        let mut columns = line.split_whitespace().skip(1);
        let mac = columns.next()?.to_ascii_lowercase();
        Some((columns.next()?.parse().ok()?, mac))
    })
}

/// The MAC behind each hotspot address, read now.
pub fn read(arp: &Path, leases: &Path) -> HashMap<Ipv4Addr, String> {
    let text = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let mut macs: HashMap<_, _> = parse_leases(&text(leases)).collect();
    macs.extend(parse_arp(&text(arp)));
    macs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_neighbour_table_wins_and_a_lease_fills_in() {
        let dir = tempfile::tempdir().unwrap();
        let (arp, leases) = (dir.path().join("arp"), dir.path().join("leases"));
        std::fs::write(
            &arp,
            "IP address       HW type     Flags       HW address            Mask     Device\n\
             192.168.4.21     0x1         0x2         02:00:00:00:00:AA     *        br-ados\n\
             192.168.4.22     0x1         0x0         00:00:00:00:00:00     *        br-ados\n",
        )
        .unwrap();
        std::fs::write(
            &leases,
            "1767226412 02:00:00:00:00:21 192.168.4.21 ados-0001 *\n\
             1767226412 02:00:00:00:00:22 192.168.4.22 ados-0002 01:02:00:00:00:00:22\n",
        )
        .unwrap();
        let macs = read(&arp, &leases);
        assert_eq!(macs[&Ipv4Addr::new(192, 168, 4, 21)], "02:00:00:00:00:aa");
        assert_eq!(macs[&Ipv4Addr::new(192, 168, 4, 22)], "02:00:00:00:00:22");
        assert!(read(&dir.path().join("none"), &dir.path().join("none")).is_empty());
    }
}
