//! Pairing posture: the data-plane auth primitives shared by the agent's
//! native surfaces.
//!
//! The agent is paired-or-unpaired. Physical presence on the LAN is the gate
//! for an UNPAIRED agent (the claim window); once paired, a data-plane caller
//! reaching the agent from off-box must present the stored pairing key. The
//! local operator (a loopback peer that was not relayed by a proxy or tunnel,
//! nor sent by some website's page) already holds shell-level privilege that
//! exceeds API auth and is trusted past the gate.
//!
//! Who the caller is gets decided ONCE per request, at the transport edge, by
//! [`classify_caller`]: how the connection arrived ([`Arrival`]) plus the
//! request's forwarding and origin headers give one [`CallerClass`]. Every gate
//! (the HTTP unpaired-node gate, the dashboard-PIN first set, the pairing claim,
//! the direct MAVLink proxies) is a function of that value and the pairing
//! state, so no two gates can read the same caller differently.
//!
//! These primitives are protocol-level on purpose: more than one native surface
//! enforces the same posture (the HTTP control surface and the direct MAVLink
//! proxies), and a single implementation keeps them from drifting.
//! Surface-specific concerns (request-rate limiting, the HTTP public-path
//! exempt set, the short-TTL caching wrapper) live with each surface, not here.
//!
//! The pairing state is the agent's `pairing.json` (`{ "paired": bool,
//! "api_key": "..." }`). Read it with [`load_pairing`]: an absent file, or one
//! that is not `paired:true`, reads as [`Pairing::Unpaired`] (open). A file that
//! exists but cannot be read or parsed, or claims `paired:true` with no key, is
//! [`Pairing::Unreadable`] and fails closed: it may be a paired node's record on
//! a failing card, and reading it as unpaired would open the claim to anyone.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use crate::node_host::from_another_site;

mod hotspot;

pub use hotspot::{fleet_aware, hotspot_serves_fleet, is_hotspot_addr, HOTSPOT_ADDR};

/// Proxy / tunnel relay headers. Their presence means the request was forwarded by a
/// reverse proxy or tunnel (e.g. a Cloudflare Tunnel terminating on 127.0.0.1) rather
/// than originating on this host, so it must NOT qualify for on-box loopback trust.
pub const FORWARDED_HEADERS: [&str; 4] = [
    "x-forwarded-for",
    "x-real-ip",
    "forwarded",
    "cf-connecting-ip",
];

/// The resolved pairing posture read from `pairing.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pairing {
    /// No pairing on file: the data plane is open (LAN presence is the gate).
    Unpaired,
    /// Paired with this exact key required from an off-box caller.
    Paired(String),
    /// The file exists but could not be read or parsed. Treated as paired with
    /// a key nobody can present: only the on-box operator is served.
    Unreadable,
}

/// A data-plane access decision for a paired-or-unpaired agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Admit the connection (unpaired, or on-box, or a valid key).
    Accept,
    /// Reject: the agent is paired, the caller is off-box, and it presented no
    /// key or the wrong key.
    Unauthorized,
}

/// Decide whether a data-plane connection may be admitted, independent of any
/// transport:
///
/// - **Unpaired ⇒ Accept.** A fresh agent has no key to check against. Each
///   surface narrows the unpaired posture by [`CallerClass`] itself before it
///   gets here (the HTTP edge PIN-gates the operator LAN and refuses remote
///   callers; the direct MAVLink proxies admit only
///   [`CallerClass::is_first_boot_reach`]).
/// - **Paired + [`CallerClass::OnBox`] ⇒ Accept.** The local operator already
///   holds shell-level privilege that exceeds API auth.
/// - **Paired + any other caller + a valid key ⇒ Accept.** Compared in
///   constant time.
/// - **Paired + any other caller + a missing or wrong key ⇒ Unauthorized.**
///
/// `presented_key` is the key the caller supplied (e.g. an `X-ADOS-Key`
/// header), if any.
pub fn data_plane_access(
    pairing: &Pairing,
    caller: CallerClass,
    presented_key: Option<&str>,
) -> Access {
    match pairing {
        Pairing::Unpaired => Access::Accept,
        Pairing::Unreadable if caller == CallerClass::OnBox => Access::Accept,
        Pairing::Unreadable => Access::Unauthorized,
        Pairing::Paired(expected) => {
            if caller == CallerClass::OnBox {
                return Access::Accept;
            }
            match presented_key {
                Some(presented) if constant_time_eq(presented.as_bytes(), expected.as_bytes()) => {
                    Access::Accept
                }
                _ => Access::Unauthorized,
            }
        }
    }
}

/// Compare two byte slices in time independent of where they first differ, so
/// the bearer-secret check leaks no timing signal about a partial match. A
/// length mismatch is rejected up front (the length of the stored key is not
/// itself a secret); equal-length slices are then folded together with a running
/// difference accumulator that always visits every byte. The compiler is told
/// via `std::hint::black_box` not to short-circuit the loop once a difference is
/// seen.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Config subtrees no radio lane may write: the node's trust roots.
///
/// - `security` holds the configured API key and the HMAC secret, standing
///   LAN credentials.
/// - `pairing` names the file the node's pairing key is read from.
/// - `remote_access` configures the public tunnel, including the path its
///   token is written to.
///
/// One list for both radio lanes (the relayed HTTP config write and the
/// config tunnel), so they cannot disagree about which keys are trust roots.
pub const RELAY_FORBIDDEN_CONFIG_KEYS: &[&str] = &["security", "pairing", "remote_access"];

/// Whether a config write arriving over a radio lane may not touch `key` (a
/// dotted path): the key is one of [`RELAY_FORBIDDEN_CONFIG_KEYS`] or lies
/// beneath one.
pub fn relay_config_key_forbidden(key: &str) -> bool {
    let key = key.trim();
    RELAY_FORBIDDEN_CONFIG_KEYS.iter().any(|denied| {
        key == *denied
            || key
                .strip_prefix(denied)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// Who is on the other end of a request, derived once at the transport edge by
/// [`classify_caller`].
///
/// An unpaired node is a unit someone powered on and has not claimed yet, in a
/// hangar, an office or a hotel. The obvious remedy for its exposure — bind only
/// loopback and link-local until paired — cannot be used, and the reason is
/// worth stating so nobody reaches for it again. A headless node has exactly two
/// operator lifelines and NEITHER is loopback or link-local: the AP hotspot on
/// `192.168.4.1` (the primary first-boot route) and the USB gadget on
/// `192.168.7.1`. Binding them away would leave a fresh unit reachable only from
/// a shell the customer does not have. There is also no runtime re-bind:
/// listeners are bound once at startup, so a bind keyed on pairing would need a
/// service restart at the exact moment the operator is mid-claim on that socket.
///
/// So the gate is drawn at the caller, per request, where it follows pairing
/// state in both directions with no restart. The honest limitation is that this
/// is request-layer defence: the port stays open and a refused caller receives a
/// refusal rather than finding nothing listening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerClass {
    /// A loopback peer whose request carries none of [`FORWARDED_HEADERS`] and
    /// was not sent by a page from another site: the local operator (the `ados`
    /// CLI, the on-node cockpit, a root-owned job), who already holds
    /// shell-level privilege that exceeds API auth.
    OnBox,
    /// A first-boot lifeline: IPv4 link-local, or a peer reached through the
    /// agent's own AP hotspot (`192.168.4.1`) or USB gadget (`192.168.7.1`)
    /// address, or an IPv6 link-local peer on one of those two interfaces. These
    /// are the surfaces a fresh unit is reached from and its PIN is first set
    /// on. The subnet alone is not enough: a home or office LAN can be numbered
    /// `192.168.4.0/24` too, and every host on it would otherwise be a lifeline.
    Lifeline,
    /// A client of a network the fleet's drones join: the agent's own hotspot once
    /// it serves a fleet ([`hotspot_serves_fleet`]), or the operator's Wi-Fi
    /// router once this station also keeps the router's passphrase
    /// ([`crate::fleet_join::FLEET_ROUTER_PSK_FILE`]). Every drone and everyone
    /// who was handed a join file is on that network, so being there proves
    /// nothing any more, for good. On a drone it is a client of either network
    /// while the drone waits to join ([`crate::fleet_join::PENDING_FILE`]). While
    /// unpaired such a caller gets the public routes; everything else, the claim
    /// included, takes the dashboard PIN, and it may not set the first one.
    FleetHotspot,
    /// Any other RFC1918 private-LAN peer (`10/8`, `172.16/12`, `192.168/16`),
    /// or an IPv6 link-local peer on any other interface: plausibly the
    /// operator's own browser on the local network rather than a public-WAN
    /// host, or a peer on the operator's tailnet. Trusted less than a lifeline:
    /// while unpaired the HTTP surface serves it data only behind a dashboard PIN
    /// session, and the direct MAVLink proxies do not serve it at all.
    OperatorLan,
    /// Everything else: a public-WAN host, ANY request that carries a
    /// proxy-forwarding header (a reverse proxy or tunnel, including one that
    /// terminates on this host's loopback), a page from another site open in a
    /// browser on this host, or a caller whose address is unknown.
    Remote,
}

impl CallerClass {
    /// Whether this caller may reach an UNPAIRED node's data plane with no
    /// credential at all: the local operator and the first-boot lifelines.
    pub fn is_first_boot_reach(self) -> bool {
        matches!(self, CallerClass::OnBox | CallerClass::Lifeline)
    }
}

/// The agent's address on its USB gadget, a /24.
const USB_ADDR: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 7, 1);

/// The agent-owned first-boot addresses: the AP hotspot gateway and the USB
/// gadget address. A private-LAN peer is a lifeline only when it reached one of
/// these.
pub const LIFELINE_LOCAL_ADDRS: [std::net::Ipv4Addr; 2] = [HOTSPOT_ADDR, USB_ADDR];

/// How a connection arrived: who it is from, which local address it reached,
/// and whether it came in over one of the node's own lifeline interfaces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Arrival {
    /// The peer address, `None` when it could not be determined.
    pub peer: Option<IpAddr>,
    /// The address the connection arrived on (the accepted socket's local
    /// address; see [`local_addr_toward`] for a transport that has none).
    pub local: Option<IpAddr>,
    /// The one of [`LIFELINE_LOCAL_ADDRS`] on the interface an IPv6 link-local
    /// `peer` sits on. Every interface answers on `fe80::/10`, so the address
    /// says nothing about which one it came in on; the socket's scope id does.
    pub lifeline_link: Option<std::net::Ipv4Addr>,
}

impl Arrival {
    /// The arrival of an accepted connection (or a received datagram). The
    /// interfaces are read only for an IPv6 link-local peer.
    pub fn new(peer: SocketAddr, local: Option<SocketAddr>) -> Self {
        Self {
            peer: Some(peer.ip()),
            local: local.map(|l| l.ip()),
            lifeline_link: is_link_local_v6(peer.ip())
                .then(|| [Some(peer), local].into_iter().flatten().find_map(scope_of))
                .flatten()
                .and_then(|scope| lifeline_addr_on(scope, interface_v4_addrs())),
        }
    }
}

/// The interface index a scoped IPv6 socket address names.
fn scope_of(addr: SocketAddr) -> Option<u32> {
    match addr {
        SocketAddr::V6(v6) if v6.scope_id() != 0 => Some(v6.scope_id()),
        _ => None,
    }
}

/// The one of [`LIFELINE_LOCAL_ADDRS`] interface `scope` carries.
fn lifeline_addr_on(
    scope: u32,
    addrs: impl IntoIterator<Item = (u32, std::net::Ipv4Addr)>,
) -> Option<std::net::Ipv4Addr> {
    addrs
        .into_iter()
        .find(|(index, addr)| *index == scope && LIFELINE_LOCAL_ADDRS.contains(addr))
        .map(|(_, addr)| addr)
}

/// Every IPv4 address on this host with its interface index. Empty when the
/// interfaces cannot be read, which grants no lifeline trust.
#[cfg(unix)]
fn interface_v4_addrs() -> Vec<(u32, std::net::Ipv4Addr)> {
    let Ok(addrs) = nix::ifaddrs::getifaddrs() else {
        return Vec::new();
    };
    addrs
        .filter_map(|ifa| {
            let v4 = ifa.address?.as_sockaddr_in()?.ip();
            let index = nix::net::if_::if_nametoindex(ifa.interface_name.as_str()).ok()?;
            Some((index, v4))
        })
        .collect()
}

#[cfg(not(unix))]
fn interface_v4_addrs() -> Vec<(u32, std::net::Ipv4Addr)> {
    Vec::new()
}

/// fe80::/10, IPv6 link-local unicast.
fn is_link_local_v6(ip: IpAddr) -> bool {
    matches!(ip.to_canonical(), IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80)
}

/// Classify a caller from how its connection arrived and its request headers.
///
/// `header` returns a request header by (lowercase) name; a transport with no
/// headers (a raw TCP or UDP socket) passes `|_| None`. A request carrying any
/// of [`FORWARDED_HEADERS`] was relayed by a proxy or tunnel, so its socket
/// address says nothing about where it came from: it is [`CallerClass::Remote`]
/// whatever the peer is. That is what keeps a tunnel terminating on `127.0.0.1`
/// from reading as the local operator, a first-boot lifeline, or a PIN claimant.
/// A loopback request sent by a page from another site
/// ([`crate::node_host::from_another_site`]) is `Remote` too: the browser is on
/// this computer, the page's author is not.
///
/// Lifeline trust for a private-LAN peer requires the local address to be one
/// of [`LIFELINE_LOCAL_ADDRS`], so a LAN that merely shares the AP's numbering
/// is the operator LAN, not a lifeline. An unknown local address grants no such
/// trust. An IPv6 link-local peer needs [`Arrival::lifeline_link`].
///
/// An unknown peer is [`CallerClass::Remote`]: an unidentifiable caller is
/// exactly the one these gates exist for. An IPv4 address mapped onto IPv6 is
/// classified as the IPv4 address it carries.
///
/// `tailnet_locals` are this host's own Tailscale addresses (see
/// [`crate::tailnet::own_tailnet_addrs`]). A peer in the Tailscale ranges that
/// reached one of them is the operator on their own tailnet, which is
/// [`CallerClass::OperatorLan`]. The local-address condition is what keeps a
/// carrier-grade NAT peer (the same `100.64.0.0/10` range on a cellular uplink)
/// from reading as a tailnet caller.
///
/// What the addresses say is corrected by [`fleet_aware`], so every listener
/// that classifies its callers here stops trusting the drones' networks at the
/// same moment.
pub fn classify_caller<'h>(
    arrival: &Arrival,
    header: impl Fn(&str) -> Option<&'h [u8]>,
    tailnet_locals: &[IpAddr],
) -> CallerClass {
    fleet_aware(class_by_address(arrival, header, tailnet_locals), arrival)
}

/// [`classify_caller`] before [`fleet_aware`].
fn class_by_address<'h>(
    arrival: &Arrival,
    header: impl Fn(&str) -> Option<&'h [u8]>,
    tailnet_locals: &[IpAddr],
) -> CallerClass {
    let Some(peer) = arrival.peer else {
        return CallerClass::Remote;
    };
    if FORWARDED_HEADERS.iter().any(|h| header(h).is_some()) {
        return CallerClass::Remote;
    }
    if crate::tailnet::is_tailnet_caller(peer, arrival.local, tailnet_locals) {
        return CallerClass::OperatorLan;
    }
    let on_lifeline_addr = matches!(
        arrival.local.map(|l| l.to_canonical()),
        Some(IpAddr::V4(l)) if LIFELINE_LOCAL_ADDRS.contains(&l)
    );
    match peer.to_canonical() {
        ip if ip.is_loopback() => {
            if from_another_site(header) {
                CallerClass::Remote
            } else {
                CallerClass::OnBox
            }
        }
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_link_local() || (on_lifeline_addr && is_rfc1918_v4(o)) {
                CallerClass::Lifeline
            } else if is_rfc1918_v4(o) {
                CallerClass::OperatorLan
            } else {
                CallerClass::Remote
            }
        }
        ip if is_link_local_v6(ip) => {
            if arrival.lifeline_link.is_some() {
                CallerClass::Lifeline
            } else {
                CallerClass::OperatorLan
            }
        }
        IpAddr::V6(_) => CallerClass::Remote,
    }
}

/// The local address this host would use to reach `peer`: the kernel's route
/// choice, read by connecting an unbound UDP socket (no packet is sent). For a
/// transport that has no per-connection local address (a UDP listener bound to
/// the wildcard), this is the address a reply to the peer leaves from, which is
/// the interface the peer sits on. `None` when no route exists.
pub fn local_addr_toward(peer: IpAddr) -> Option<IpAddr> {
    let peer = peer.to_canonical();
    let bind: std::net::SocketAddr = match peer {
        IpAddr::V4(_) => (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = std::net::UdpSocket::bind(bind).ok()?;
    socket.connect((peer, 9)).ok()?;
    socket.local_addr().ok().map(|a| a.ip())
}

/// True when an IPv4 octet array is in an RFC1918 private range: `10.0.0.0/8`,
/// `172.16.0.0/12`, or `192.168.0.0/16`.
fn is_rfc1918_v4(o: [u8; 4]) -> bool {
    match o {
        [10, _, _, _] => true,
        [172, b, _, _] => (16..=31).contains(&b),
        [192, 168, _, _] => true,
        _ => false,
    }
}

/// The node's `pairing.json`: `ADOS_PAIRING_JSON` when set, else
/// `/etc/ados/pairing.json`.
pub fn pairing_json_path() -> std::path::PathBuf {
    std::env::var_os("ADOS_PAIRING_JSON")
        .map(Into::into)
        .unwrap_or_else(|| "/etc/ados/pairing.json".into())
}

/// Load the pairing posture from a `pairing.json`. An absent file, or a state
/// that is not `paired:true`, is [`Pairing::Unpaired`] (open). A file that
/// exists but cannot be read or parsed as a JSON object, or that says
/// `paired:true` without a key, is [`Pairing::Unreadable`] (closed).
pub fn load_pairing(path: &Path) -> Pairing {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Pairing::Unpaired,
        Err(_) => return Pairing::Unreadable,
    };
    let Ok(serde_json::Value::Object(value)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Pairing::Unreadable;
    };
    let paired = value
        .get("paired")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let key = value.get("api_key").and_then(|v| v.as_str());
    match (paired, key) {
        (true, Some(k)) if !k.is_empty() => Pairing::Paired(k.to_string()),
        (true, _) => Pairing::Unreadable,
        _ => Pairing::Unpaired,
    }
}

#[cfg(test)]
mod tests;
