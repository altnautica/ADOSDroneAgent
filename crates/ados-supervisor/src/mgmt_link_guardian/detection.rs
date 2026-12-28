//! Link-health detection + management-interface resolution for the guardian.
//!
//! The three-signal health check (carrier, routable lease, gateway reachability)
//! and the interface picker are pure and unit-tested on every host. The Linux
//! signal-collection edges (sysfs carrier read, `ip -4 addr`, `ip -4 route`,
//! `ip neighbor`, the driver / wireless sysfs reads) are `#[cfg(target_os =
//! "linux")]` and absent on a non-Linux dev host.

use std::collections::HashSet;

/// The three-signal verdict on the operator's management link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthVerdict {
    /// Carrier up, a routable lease, and the gateway answers: a working path.
    Healthy,
    /// Carrier up + a lease, but the gateway does not answer ARP — the link is
    /// up yet passes no traffic (the foreign-domain / dead-data-path case).
    Degraded,
    /// No carrier or no routable lease: the link is physically or
    /// configurationally down.
    Down,
}

/// The three independent link signals folded into a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkSignals {
    pub carrier: bool,
    pub has_lease: bool,
    pub gateway_reachable: bool,
}

/// Pure verdict. `Down` dominates: a missing carrier or lease is `Down`
/// regardless of the gateway; carrier + lease with an unreachable gateway is
/// `Degraded` (up-but-no-data-path); all three good is `Healthy`.
pub fn verdict_of(s: LinkSignals) -> HealthVerdict {
    if !s.carrier || !s.has_lease {
        HealthVerdict::Down
    } else if !s.gateway_reachable {
        HealthVerdict::Degraded
    } else {
        HealthVerdict::Healthy
    }
}

/// The transport class of a management interface, used to drop the Wi-Fi-only
/// rung on a wired link and to label the heartbeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Ethernet,
    Wifi,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Ethernet => "ethernet",
            Transport::Wifi => "wifi",
        }
    }
}

/// A resolved management interface: the interface name + its transport class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedIface {
    pub iface: String,
    pub transport: Transport,
}

/// One physical interface the picker considers as a management-link candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfaceCandidate {
    pub name: String,
    /// The interface's stable identity (its device's bus path, else its MAC):
    /// names are reassigned across re-enumeration.
    pub id: String,
    pub transport: Transport,
    /// Whether the interface has a link right now.
    pub carrier: bool,
    /// True when this is the WFB injection adapter (a Realtek monitor-mode
    /// radio) — never a management link, never to be touched by a repair.
    pub is_injection: bool,
    /// True when this is a virtual / loopback / mesh-carrier interface.
    pub is_virtual: bool,
    /// True when this radio serves the node's own access point. It holds an
    /// address and never a gateway, so it reads as a broken client link, and
    /// repairing it drops the operator's phone or laptop off the setup network.
    pub is_access_point: bool,
}

impl IfaceCandidate {
    /// Whether the guardian may watch and repair this interface, given the
    /// identities that have carried a link so far. A wired port that never had
    /// a link has nothing to repair.
    pub fn repairable(&self, ever_up: &HashSet<String>) -> bool {
        !self.is_injection
            && !self.is_virtual
            && !self.is_access_point
            && (self.transport == Transport::Wifi || ever_up.contains(&self.id))
    }
}

/// Add the identity of every candidate that has a link now to `ever_up`.
pub fn note_carriers(candidates: &[IfaceCandidate], ever_up: &mut HashSet<String>) {
    for c in candidates.iter().filter(|c| c.carrier) {
        if !ever_up.contains(&c.id) {
            ever_up.insert(c.id.clone());
        }
    }
}

// ---------------------------------------------------------------------------
// Pure parsing + classification (unit-tested on every host)
// ---------------------------------------------------------------------------

/// True when an interface's `carrier` sysfs file reads `1` (link up). A `0` or
/// an unreadable file (admin-down interface) is not a carrier. Pure.
pub fn parse_carrier(text: &str) -> bool {
    text.trim() == "1"
}

/// True when `ip -4 addr show dev <if>` output carries a routable IPv4 address:
/// an `inet` line whose address is not loopback (`127.`) and not link-local
/// (`169.254.`). Pure.
pub fn parse_has_routable_ipv4(text: &str) -> bool {
    for line in text.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("inet ") else {
            continue;
        };
        let addr = rest.split('/').next().unwrap_or("").trim();
        if addr.is_empty() || addr.starts_with("127.") || addr.starts_with("169.254.") {
            continue;
        }
        return true;
    }
    false
}

/// Parse the interface carrying the kernel default route out of `ip route`
/// output: the first `dev <iface>` on a `default ...` line, or `None`. Pure.
pub fn parse_default_route_iface(text: &str) -> Option<String> {
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.first() == Some(&"default") {
            if let Some(idx) = parts.iter().position(|p| *p == "dev") {
                if let Some(iface) = parts.get(idx + 1) {
                    return Some((*iface).to_string());
                }
            }
        }
    }
    None
}

/// Parse the gateway out of `ip -4 route show default ...` output: the `via
/// <gw>` token on the `default` line, or `None`. Pure.
pub fn parse_gateway(text: &str) -> Option<String> {
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.first() == Some(&"default") {
            if let Some(idx) = parts.iter().position(|p| *p == "via") {
                if let Some(gw) = parts.get(idx + 1) {
                    return Some((*gw).to_string());
                }
            }
        }
    }
    None
}

/// Parse gateway reachability from `ip neighbor show <gw> dev <if>` output. A
/// usable cached neighbour (REACHABLE / STALE / DELAY / PROBE) means the gateway
/// answers ARP; INCOMPLETE / FAILED / an absent entry means the data path is
/// dead. Pure.
pub fn parse_neighbor_reachable(text: &str) -> bool {
    for line in text.lines() {
        let upper = line.to_ascii_uppercase();
        if upper.contains("REACHABLE")
            || upper.contains("STALE")
            || upper.contains("DELAY")
            || upper.contains("PROBE")
        {
            return true;
        }
    }
    false
}

/// Whether to confirm a passive "gateway unreachable" with an active ping. A
/// passive neighbour-cache read reports a stale or absent entry as unreachable
/// even when the gateway answers; on an otherwise-up link (carrier + lease) that
/// is exactly the false-negative an active probe resolves, so the guardian is
/// not pinned in `Degraded` after its own repair churns the neighbour entry with
/// no traffic to re-resolve it. A down link (no carrier / no lease) is `Down`
/// regardless and needs no probe. Pure.
pub fn should_active_probe_gateway(
    passive_reachable: bool,
    carrier: bool,
    has_lease: bool,
) -> bool {
    !passive_reachable && carrier && has_lease
}

/// True when an interface NAME denotes a wireless device by the conventional
/// kernel prefixes (`wlan*`, the predictable `wlp*` / `wlx*`, and `wwan*`).
/// Pure. Used as the authoritative first signal for wireless classification so
/// the WFB injection radio is never misclassified as a wired management primary
/// when its `wireless` / `phy80211` sysfs nodes are transiently unreadable
/// during monitor-mode bring-up and regulatory-domain churn.
pub fn is_wireless_name(iface: &str) -> bool {
    iface.starts_with("wlan")
        || iface.starts_with("wlp")
        || iface.starts_with("wlx")
        || iface.starts_with("wwan")
}

/// True when an interface name denotes a virtual / loopback / mesh-carrier
/// device that is never the operator's management link. The USB-tether `usb*`
/// netdev is deliberately NOT excluded (it is a real management path on the
/// ground station). Pure.
pub fn is_virtual_or_loopback(iface: &str) -> bool {
    let n = iface;
    n == "lo"
        || n.starts_with("docker")
        || n.starts_with("veth")
        || n.starts_with("br-")
        || n.starts_with("virbr")
        || n.starts_with("wg")
        || n.starts_with("tun")
        || n.starts_with("tap")
        || n.starts_with("bond")
        || n.starts_with("dummy")
        || n.starts_with("bat")
        || n.starts_with("nm-")
        || n.starts_with("vnet")
}

/// The interfaces `iw dev` reports in access-point mode. Each interface prints
/// an `Interface <name>` line followed by its attributes, `type` among them.
/// Pure.
pub fn parse_ap_ifaces(iw_dev: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut current = None;
    for line in iw_dev.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("Interface ") {
            current = Some(name.trim());
        } else if line == "type AP" {
            out.extend(current.map(str::to_string));
        }
    }
    out
}

/// The interface a hostapd config serves on (its `interface=` line). Pure.
pub fn parse_hostapd_iface(conf: &str) -> Option<String> {
    conf.lines()
        .find_map(|l| l.trim().strip_prefix("interface="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Pick the management interface, given the current default-route interface, the
/// last-known management interface, and the live candidate set. Prefers the
/// current default-route holder; falls back to the last-known one (when the
/// route is momentarily gone but the interface still exists); else a structural
/// pick (wired Ethernet over Wi-Fi). Never returns an interface that is not
/// [`IfaceCandidate::repairable`]. Pure.
pub fn pick_managed_iface(
    default_route_iface: Option<&str>,
    last_known: Option<&str>,
    candidates: &[IfaceCandidate],
    ever_up: &HashSet<String>,
) -> Option<ManagedIface> {
    let valid = |name: &str| {
        candidates
            .iter()
            .find(|c| c.name == name && c.repairable(ever_up))
    };
    if let Some(d) = default_route_iface {
        if let Some(c) = valid(d) {
            return Some(ManagedIface {
                iface: c.name.clone(),
                transport: c.transport,
            });
        }
    }
    if let Some(l) = last_known {
        if let Some(c) = valid(l) {
            return Some(ManagedIface {
                iface: c.name.clone(),
                transport: c.transport,
            });
        }
    }
    candidates
        .iter()
        .filter(|c| c.repairable(ever_up))
        .min_by_key(|c| match c.transport {
            Transport::Ethernet => 0u8,
            Transport::Wifi => 1u8,
        })
        .map(|c| ManagedIface {
            iface: c.name.clone(),
            transport: c.transport,
        })
}

// ---------------------------------------------------------------------------
// Linux OS edges
// ---------------------------------------------------------------------------

/// Collect the three link signals for an interface. Reads the carrier sysfs
/// file, `ip -4 addr` for a routable lease, and the interface's default-route
/// gateway then its neighbour entry. All reads are read-only.
#[cfg(target_os = "linux")]
pub async fn collect_signals(iface: &str) -> LinkSignals {
    let carrier = iface_carrier(iface).await;
    let has_lease = match super::run_output("ip", &["-4", "addr", "show", "dev", iface]).await {
        Some(o) => parse_has_routable_ipv4(&o),
        None => false,
    };
    let gateway =
        match super::run_output("ip", &["-4", "route", "show", "default", "dev", iface]).await {
            Some(o) => parse_gateway(&o),
            None => None,
        };
    // Passive neighbour-cache read first (cheap, generates no traffic).
    let passive_reachable = match &gateway {
        Some(g) => match super::run_output("ip", &["neighbor", "show", g, "dev", iface]).await {
            Some(o) => parse_neighbor_reachable(&o),
            None => false,
        },
        None => false,
    };
    // A passive "unreachable" on an otherwise-up link is the stale/absent-ARP
    // false-negative that can pin the guardian in Degraded after its own repair
    // churned the neighbour entry with no traffic to re-resolve it. Confirm with
    // one active, interface-bound ping (which forces ARP re-resolution) before
    // trusting the passive verdict.
    let gateway_reachable = if should_active_probe_gateway(passive_reachable, carrier, has_lease) {
        match &gateway {
            Some(g) => active_gateway_probe(iface, g).await,
            None => false,
        }
    } else {
        passive_reachable
    };
    LinkSignals {
        carrier,
        has_lease,
        gateway_reachable,
    }
}

/// Actively confirm gateway reachability with a single interface-bound ping.
/// Forces ARP (re-)resolution so a stale or absent neighbour cache cannot report
/// a live gateway as dead — the false-negative that otherwise pins the guardian
/// in `Degraded` after a repair churns the neighbour entry. One ICMP echo with a
/// 1 s timeout; false when ping is unavailable or the gateway stays silent.
/// Read-only with respect to configuration.
#[cfg(target_os = "linux")]
async fn active_gateway_probe(iface: &str, gateway: &str) -> bool {
    super::run_status("ping", &["-c", "1", "-W", "1", "-I", iface, gateway]).await
}

/// The interface carrying the kernel default route, or `None`. Read-only.
#[cfg(target_os = "linux")]
pub async fn default_route_iface() -> Option<String> {
    let out = super::run_output("ip", &["-4", "route", "show", "default"]).await?;
    parse_default_route_iface(&out)
}

/// Enumerate the physical interfaces under `/sys/class/net`, classifying each as
/// injection / virtual / access point and reading its transport, carrier and
/// identity. Read-only.
#[cfg(target_os = "linux")]
pub async fn collect_candidates() -> Vec<IfaceCandidate> {
    let mut out = Vec::new();
    let access_points = access_point_ifaces().await;
    let Ok(mut rd) = tokio::fs::read_dir("/sys/class/net").await else {
        return out;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty() {
            continue;
        }
        let is_virtual = is_virtual_or_loopback(&name);
        let driver = driver_name(&name).await;
        // Driver plus USB VID:PID through the same table the radio selects
        // its adapter from, so a flight radio on a mainline driver is still
        // recognised as the radio and never as a management link.
        let is_injection =
            ados_protocol::netif::is_wfb_adapter(&driver, ados_protocol::netif::usb_vid_pid(&name));
        let transport = if is_wireless(&name).await {
            Transport::Wifi
        } else {
            Transport::Ethernet
        };
        out.push(IfaceCandidate {
            id: iface_identity(&name).await,
            carrier: iface_carrier(&name).await,
            is_access_point: access_points.contains(&name),
            name,
            transport,
            is_injection,
            is_virtual,
        });
    }
    out
}

/// The interfaces serving the node's own hotspot: every radio the kernel has in
/// AP mode, plus the ones a hostapd that is running is configured on (it
/// switches the mode a moment after it starts).
#[cfg(target_os = "linux")]
async fn access_point_ifaces() -> HashSet<String> {
    use ados_protocol::netif::{hostapd_unit, HOSTAPD_CONF_DIR};
    let mut out = match super::run_output("iw", &["dev"]).await {
        Some(o) => parse_ap_ifaces(&o),
        None => HashSet::new(),
    };
    let Ok(mut configs) = tokio::fs::read_dir(HOSTAPD_CONF_DIR).await else {
        return out;
    };
    while let Ok(Some(entry)) = configs.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".conf") else {
            continue;
        };
        if super::run_status("systemctl", &["is-active", "--quiet", &hostapd_unit(id)]).await {
            let conf = tokio::fs::read_to_string(entry.path())
                .await
                .unwrap_or_default();
            out.extend(parse_hostapd_iface(&conf));
        }
    }
    out
}

/// True when an interface's carrier sysfs file reads up.
#[cfg(target_os = "linux")]
async fn iface_carrier(iface: &str) -> bool {
    tokio::fs::read_to_string(format!("/sys/class/net/{iface}/carrier"))
        .await
        .map(|s| parse_carrier(&s))
        .unwrap_or(false)
}

/// A stable identity for an interface: the resolved bus path of its device
/// (same for a USB NIC re-enumerating on the same port), else its MAC, else
/// the name for a device-less virtual interface.
#[cfg(target_os = "linux")]
async fn iface_identity(iface: &str) -> String {
    if let Ok(path) = tokio::fs::canonicalize(format!("/sys/class/net/{iface}/device")).await {
        return path.to_string_lossy().into_owned();
    }
    match tokio::fs::read_to_string(format!("/sys/class/net/{iface}/address")).await {
        Ok(mac) if !mac.trim().is_empty() => mac.trim().to_string(),
        _ => iface.to_string(),
    }
}

/// Read the kernel driver bound to an interface from
/// `/sys/class/net/<if>/device/driver` (a symlink ending with the driver name).
/// Empty when it cannot be read (a virtual interface has no backing device).
#[cfg(target_os = "linux")]
async fn driver_name(iface: &str) -> String {
    let link = format!("/sys/class/net/{}/device/driver", iface);
    tokio::fs::read_link(&link)
        .await
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
        .unwrap_or_default()
}

/// True when an interface is wireless. The interface name is the authoritative
/// first signal (so a transiently-unreadable sysfs during monitor-mode churn
/// can never demote the injection radio to "wired"); the `wireless` /
/// `phy80211` sysfs nodes are the fallback for non-conventionally-named NICs.
#[cfg(target_os = "linux")]
async fn is_wireless(iface: &str) -> bool {
    is_wireless_name(iface)
        || tokio::fs::metadata(format!("/sys/class/net/{}/wireless", iface))
            .await
            .is_ok()
        || tokio::fs::metadata(format!("/sys/class/net/{}/phy80211", iface))
            .await
            .is_ok()
}

#[cfg(test)]
mod tests;
