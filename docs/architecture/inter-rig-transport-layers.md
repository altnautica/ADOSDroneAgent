# Inter-rig transport layers

This page describes how a drone and its ground station talk to each other,
which transport carries which kind of traffic, and the rules for using each
one. ADOS Drone Agent is local-first and field-deployed: the link between the
two rigs keeps working when the operator has no LAN and no Internet.

Two kinds of link connect a drone to its ground station, and they rank equally:
the **WFB radio** and **WiFi**. The WiFi is either the **ground-station
hotspot** or a **fleet router** that the operator has entered in the ground
station. A drone may have the radio, WiFi or both.

## The layers

### WFB radio

The custom 5 GHz radio link: RTL8812EU adapters sending raw 802.11 frames,
managed by `wfb_tx` and `wfb_rx` or by the userspace radio driver that takes
their place. It needs no access point and has the longest range.

The link multiplexes several streams, each with its own id (`-p <id>`):

| Stream id | Direction | Use |
| --- | --- | --- |
| `0` | Drone → ground | Video |
| `1` | Both | Control plane: HopAnnounce and HopAck (channel-hop coordination), PresenceBeacon |
| `2` | Drone → ground | Auxiliary lane: MAVLink, node status and identity, HTTP responses, pilot state, application data |
| `3` | Ground → drone | Auxiliary lane: MAVLink, HTTP requests, pilot input, link feedback, application commands |
| `127`, `255` | One each way, short-lived | Bind tunnel while pairing |

The frames that keep the radio link itself alive travel only here. That means
the hop coordination frames and the presence beacons: they describe the radio
channel, so they belong on it. Both are small. A HopAnnounce is 51 bytes, and
a PresenceBeacon is 68 bytes every 10 seconds.

The swarm beacon is also a radio frame, on a lane of its own beside these
streams. Every drone hears every other drone directly, with no ground station
in the path.

### Ground-station hotspot

A 5 GHz WiFi network that the ground station itself hosts, on radios that are
not used for WFB. It carries video, MAVLink, HTTP and detections between a
drone and that ground station.

It is allowed where somebody else's LAN is not, because the ground station
controls every part of it: the access point, the channel, the addresses and
the credentials. The ground station is always at `192.168.4.1`, so nothing on
this path needs a broadcast or a name lookup.

- **Joining.** A drone joins with a file the ground station made. The file
  holds the network name, the passphrase, the ground station's public key and a
  token that expires. The drone makes its own pairing key and gives it to the
  ground station when it joins. Everyone on the hotspot can read what is sent
  there, so the join and its answer are sealed with that public key. A token
  lets a new drone in; it never replaces one that is registered.
- **Access.** The network passphrase alone opens nothing. A pairing key is not
  sent on an HTTP or WebSocket call to a drone: the ground station shows a
  ticket made with it, for that one request, and the drone proves its answer
  with the same key (`crates/ados-fleet-link/`). On a WebSocket every message
  is signed both ways, so whoever passes the handshake on can still put
  nothing in, change nothing and repeat nothing. Neither side's wall clock
  matters. The video needs a password derived from the same key.
- **What stays off it.** Hop coordination, presence beacons and the bind
  exchange never use the hotspot. A drone that has only the hotspot has no
  hop coordination, no radio presence and no swarm beacon.

### Fleet router

An ordinary WiFi router or access point that the operator has entered in the
ground station (`network.fleet_router`). The ground station is on it by
Ethernet and the drones are on its WiFi. It carries the same traffic as the
hotspot: video, MAVLink, HTTP and detections. Both may run at the same time.

The ground station does not host this network. It is allowed all the same,
because the operator chose it for the fleet and the ground station knows what
it needs to: the network name, the passphrase and its own address there.
Nothing on this path needs a broadcast or a name lookup.

- **Addresses.** The router runs its own network and DHCP, and reserves one
  address for the ground station. The network must be a private IPv4 `/24`,
  for example `192.168.50.0/24`. It cannot be `192.168.4.0/24` or
  `192.168.7.0/24`, which the ground station uses for its hotspot and USB. A
  drone whose address is outside the hotspot's `/24` is on the router.
- **Joining.** A drone joins with the same kind of file as for the hotspot. It
  holds the router's network name and passphrase and the ground station's
  address on the router. The network name must not be hidden, and the security
  is WPA2 or mixed WPA2/WPA3.
- **Access.** The router is not trusted, and neither is anyone on it. The join
  is sealed and every call is proven, exactly as on the hotspot. An unpaired
  ground station makes no join file for the router. Once it has a station key
  and a router passphrase, it gives a caller on the router no access without
  its PIN while it is unpaired.
- **A changed address.** If the router gives the ground station another
  address, the ground station tells each connected drone with an authenticated
  call, and warns the operator to reserve the old one.
- **What stays off it.** Hop coordination, presence beacons, the bind exchange
  and the swarm beacon, as on the hotspot. The ground station cannot read the
  router's airtime either, so it does not move drones between the router and
  the radio to save airtime.

### Operator network (fallback)

The operator's own tailnet (Tailscale) or a Cloudflare tunnel. Mission Control
uses it to reach a node when the two are not on the same network. The node
publishes its control surface over HTTPS on the tailnet; there is no hosted
relay.

It carries MAVLink, status and video over an internet path. Its latency and
jitter make it unfit for radio coordination, and it does not replace either
drone-to-ground transport.

### Somebody else's LAN (convenience)

Any other WiFi or Ethernet network that the ground station does not host, such
as the operator's office or home network. A network is a fleet router only once
the operator has entered it as one. Mission Control uses somebody else's LAN to
reach a node's web UI, setup pages, plugin installs and logs.

It never carries drone-to-ground traffic. It is usually absent or unreliable in
the field, and neither rig controls it. Removing it breaks nothing between the
drone and the ground station.

### Offline / autonomous (degraded)

The drone flies an uploaded mission with no live link to the ground station,
and the ground station queues fleet operations to sync later. That queue is not
implemented in the current release; the architecture does not rule it out.

## Allowed and forbidden uses

| Traffic | Allowed on | Forbidden on |
| --- | --- | --- |
| Pair / bind keypair exchange | WFB radio (bind tunnel) | Every other layer |
| HopAnnounce / HopAck | WFB radio (stream 1) | Every other layer |
| PresenceBeacon | WFB radio (stream 1) | Every other layer |
| Swarm beacon | WFB radio (its own lane) | Every other layer |
| Video, drone to ground station | WFB radio (stream 0), ground-station hotspot, fleet router | Operator network, somebody else's LAN |
| MAVLink, drone to ground station | WFB radio (streams 2 and 3), ground-station hotspot, fleet router | Operator network, somebody else's LAN |
| HTTP, ground station to drone | WFB radio (streams 2 and 3), ground-station hotspot, fleet router | Operator network, somebody else's LAN |
| Detections, drone to ground station | WFB radio (streams 2 and 3), ground-station hotspot, fleet router | Operator network, somebody else's LAN |
| Mission Control to a node | Somebody else's LAN, operator network, the hotspot or fleet router of the ground station it is joined to | WFB radio directly: the ground station relays |

If your new code talks rig to rig, ask which layer it is on. If the answer is
a network that is neither hosted by the ground station nor entered in it as the
fleet router, you have a bug.

## When a drone has both links

The two links are the radio and WiFi, whether that is the hotspot or the fleet
router. Mission Control talks to the ground station, and the ground station
talks to the drone. The operator's connection therefore stays the same
whichever link carries the drone. Code that can use both links follows these
rules:

- **Commands and sticks use one link at a time.** The ground station picks it.
  Sending a command on both could run it twice.
- **Telemetry and heartbeats may use both.** The receiver drops the duplicates.
- **HTTP, video and detections use WiFi while the drone is heard there**, and
  the radio otherwise.

The ground station moves a drone to the radio when its WiFi is lost and the
radio hears it. It moves the drone back once WiFi has been clean for a while.

## Why somebody else's LAN is not a drone-to-ground path

Three concrete failures rule it out:

- **Consumer access points drop limited broadcasts.** `255.255.255.255` over
  the default route does not bridge from wired to wireless on most of them. The
  drone broadcasts a HopAnnounce, the ground station never sees it, and hop
  coordination breaks silently.
- **Subnet broadcasts depend on the subnet mask.** A hardcoded `/24` works on
  most networks and fails on the rest, and the agent cannot predict which one
  it is on.
- **mDNS needs a cooperative network.** It adds a dependency on avahi-daemon
  and on an access point that passes multicast. Field crews do not always have
  one.

The hotspot has none of these problems: the address is fixed, the subnet is
known, and no broadcast or mDNS lookup is involved.

A fleet router avoids them too, although the ground station does not host it.
The join file holds the ground station's address, and the drones are told when
it changes. The subnet has to be a `/24`, and the ground station refuses any
other. No broadcast or mDNS lookup is involved here either.

Hop coordination and presence still stay on the radio, because a frame that
arrives over WiFi says nothing about whether the radio link works.

## Where in the code each layer lives

| Concern | File |
| --- | --- |
| Radio processes on the drone, streams 0 to 3 | `crates/ados-radio/src/process.rs`, `crates/ados-radio/src/process/` |
| Radio processes on the ground station, one receiver set per drone | `crates/ados-groundlink/src/wfb_rx/` |
| Userspace radio driver backend | `crates/ados-radio/src/backend/userspace/` |
| Auxiliary lane framing and channels | `crates/ados-protocol/src/aux_mux.rs` |
| HopAnnounce, HopAck and PresenceBeacon frames, and their key | `crates/ados-link-model/src/hop.rs` |
| Hop supervisor and presence on the drone | `crates/ados-radio/src/daemon/hop_supervisor/` |
| Hop follower and presence on the ground station | `crates/ados-groundlink/src/presence.rs`, `crates/ados-groundlink/src/presence/` |
| Swarm beacon | `crates/ados-swarmbus/src/` |
| Bind orchestration and key storage | `crates/ados-supervisor/src/bind/` |
| Fleet slots, and each drone's WiFi address | `crates/ados-groundlink/src/fleet.rs` |
| Hotspot: access point configuration and health | `crates/ados-net/src/managers/hostapd.rs`, `crates/ados-net/src/managers/hostapd/` |
| Fleet router: settings | `crates/ados-config/src/fleet_router.rs` |
| Fleet router: the ground station's port and address on it | `crates/ados-net/src/fleet_router.rs` |
| Fleet router: a drone following a changed ground-station address | `crates/ados-control/src/routes/network_fleet_station.rs` |
| Join file and join request | `crates/ados-protocol/src/fleet_join.rs` |
| Whether a drone answers over WiFi | `crates/ados-control-core/src/lan_links.rs` |
| Which link carries each drone | `crates/ados-control-gs/src/routes/gs_fleet_bearer.rs` |
| HTTP from the ground station to a drone | `crates/ados-control-gs/src/routes/gs_relay_proxy.rs` |
| Media server on the ground station | `crates/ados-groundlink/src/daemon/ground_video/` |
| Tailnet access | `crates/ados-tailscale/src/` |

State on a node:

| State | File |
| --- | --- |
| Pair state | `/etc/ados/config.yaml` (`video.wfb` section) |
| Peer presence on the drone | `/run/ados/peer-presence.json` |
| Channel-hop state | `/run/ados/hop-supervisor.json` |
| Fleet members and the link each one uses, on the ground station | `/run/ados/fleet-members.json` |

## Code review checklist

When introducing any inter-rig path, every one of these must be true:

- The path runs on the WFB radio, on the ground station's own hotspot or on the
  fleet router the operator entered. Hop coordination, presence, bind and the
  swarm beacon run on the radio only.
- The path does not use any other network the ground station does not host, and
  does not assume the operator has Internet access.
- The path does not assume the ground station is at `192.168.4.1`. On a fleet
  router it has another address, and that address can change.
- The path does not depend on `255.255.255.255`, a subnet broadcast,
  `SO_BROADCAST` or mDNS for delivery between the drone and the ground station.
- The path is authenticated. A radio control frame is sealed with HMAC-SHA256
  under the shared pair key: use `resolve_pair_key()` on the ground station and
  `pair_key_for()` in `crates/ados-link-model/src/hop.rs`, never one of the two
  WFB key halves, which differ between the rigs. A call over the hotspot or the
  fleet router goes through `ados-fleet-link`, which never sends the drone's
  key. Being on either network proves nothing by itself, and an address says
  nothing about who answers.
- A replayed or forged message cannot command a drone.
- A command goes out on one link, never on both, and names the drone it is for.
- A link that is not there is reported as absent. It is never replaced by the
  last value heard.
- The path tolerates its transport restarting at any time. On the radio, the
  watchdog, a channel hop or an unpair can each restart the radio processes. On
  the hotspot or the fleet router, a drone can drop off and rejoin. Retry at a
  fixed interval, with no limit on attempts.
