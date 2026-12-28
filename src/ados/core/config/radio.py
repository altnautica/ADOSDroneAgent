"""Radio-lane configuration (the top-level ``radio:`` section).

Holds the auxiliary RC-radio lanes that are separate from the WFB data link
(``video.wfb``) and from the FC serial link (``mavlink``). Today that is the
CRSF/ExpressLRS block; the section exists in the model so the pin survives a
full config save (``ADOSConfig.model_dump()`` rewrites the whole YAML, so an
unmodelled section would be silently dropped on the next write).
"""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field, field_validator

from ._bounds import I8_MAX, I8_MIN, U16_MAX


class CrsfModuleConfig(BaseModel):
    """One RC transmitter module of the CRSF lane (``radio.crsf.modules[]``).

    ``id`` is the module's stable name (``m0``, ``m1``, ...), unique in the
    list. ``port`` is the serial device it is attached to. ``role`` is
    ``pilot`` (the operator RC lane under ``channel_source``; at most one) or
    ``autonomy`` (a programmatic RC lane fed only by channel injection
    addressed to this ``id``). ``link`` is an optional operator label naming
    the vehicle link the module serves; the lane does not interpret it.
    """

    id: str
    port: str
    role: Literal["pilot", "autonomy"] = "pilot"
    link: str | None = None



class CrsfConfig(BaseModel):
    """The ExpressLRS / CRSF RC control lane.

    ``device`` pins the serial node the RC transmitter module is attached to
    (e.g. ``/dev/ttyUSB0``). A pinned device is excluded from flight-controller
    serial discovery and (in ``crsf_rc`` / ``airport`` mode) owned by the RC
    lane, so plugging the module can never disturb the FC link. ``None`` = no
    pin, and the lane stands by unconfigured: a device must be pinned for the
    lane to run — it never auto-probes for a bridge.

    ``enabled`` opts the lane in. It is what makes the pinned ``device`` an
    ADOS radio-lane port: while the lane is off the pin names nothing this
    agent owns, so flight-controller discovery treats every serial node — the
    pinned one included — as an FC candidate. Node classification is by the pin
    and the lane ``mode`` alone, never by a USB bridge id: a bridge VID
    (CP2102/CH340/ESP32-S3) cannot tell an FC behind that bridge apart from an
    RC module, so only the pinned device is ever taken for the RC module.

    ``band`` selects the module's operating band class: ``dual`` (a dual-band
    Gemini module running both links), ``900`` (sub-GHz only), or ``2p4``
    (2.4 GHz only). A target for the module, surfaced on the lane's status;
    the module's own parameter system owns the actual band change.

    ``packet_rate_hz`` is the RC frame cadence the lane transmits at (the
    protocol supports 50 to 500 frames per second; the service clamps an
    out-of-range value and logs it).

    ``tx_power_dbm`` is the requested conducted TX power for the module.
    ``None`` (the default) leaves the module at its own configured default —
    the lane never fabricates a power figure; the measured power comes back
    on link-statistics telemetry.

    ``mode`` selects what the attached module carries — and who owns its
    port: ``crsf_rc`` (the RC channel lane this service transmits; the
    MAVLink router excludes the pin from FC candidacy), ``mavlink`` (the
    module runs its native MAVLink mode — the module firmware owns the CRSF
    air protocol internally — and the MAVLink router ingests the carrier as
    its FC source: the pinned ``device`` at the fixed MAVLink-mode baud of
    460800 when ``mavlink_transport`` is ``serial``, or a UDP listen on port
    14550 for ``backpack_wifi``; the RC lane holds off the port entirely and
    stands by at state ``ready`` with the mode reported. By default this
    source is telemetry-up / command-down gated — the router reads inbound
    MAVLink so the drone appears and telemetry flows, but transmits nothing
    toward the FC over the RC lane until ``mavlink_command_enabled`` is set;
    see that field), or ``airport`` (a generic serial data pipe with no ADOS
    owner yet; the lane reads ``disabled``).

    ``mavlink_command_enabled`` opens the host-to-FC command direction for
    ``mode: mavlink``. It is OFF by default and is NOT implied by opting the
    lane in or selecting ``mode: mavlink``: a fresh MAVLink-over-ELRS source
    ingests telemetry only, with the command-down direction gated closed,
    until an operator explicitly sets this for a bench-validated command
    lane. It applies solely to the MAVLink-over-ELRS source and never affects
    any other flight-controller link.

    ``channel_source`` decides what feeds the transmitted channels in
    ``crsf_rc`` mode: ``hid`` (the handset/gamepad path only — the default),
    ``inject`` (the programmatic API only), or ``hybrid`` (both, with the PIC
    arbiter's holder deciding authority).

    ``mavlink_transport`` selects the carrier for ``mode: mavlink``:
    ``serial`` (the module's USB-serial port) or ``backpack_wifi`` (the
    module's WiFi backpack UDP bridge).

    ``relay_role`` declares this node's part in an RC relay chain: ``none``
    (not relaying — the default), ``repeater`` (a pure CRSF repeater), or
    ``agent_last_mile`` (an agent relay driving the ELRS last mile).

    ``modules`` lists the RC transmitter modules the lane runs, each with its
    own serial transport and link statistics. Empty (the default) means the
    single pinned ``device`` is the one pilot module ``m0``; when the list
    has entries it replaces that pin for the RC lane.
    """

    enabled: bool = False
    device: str | None = None
    band: Literal["dual", "900", "2p4"] = "dual"
    packet_rate_hz: int = Field(default=150, ge=0, le=U16_MAX)
    tx_power_dbm: int | None = Field(default=None, ge=I8_MIN, le=I8_MAX)
    mode: Literal["crsf_rc", "mavlink", "airport"] = "crsf_rc"
    channel_source: Literal["hid", "inject", "hybrid"] = "hid"
    mavlink_transport: Literal["serial", "backpack_wifi"] = "serial"
    mavlink_command_enabled: bool = False
    relay_role: Literal["none", "repeater", "agent_last_mile"] = "none"
    modules: list[CrsfModuleConfig] = []


class TunnelConfig(BaseModel):
    """The config-over-radio channel (a MAVLink-TUNNEL request/response lane on
    the radio's auxiliary application lane).

    It lets a node reachable only over the radio link (WFB carries no IP) have
    its ``/api/config`` read and written from the ground. It carries CONFIG
    request/response ONLY — never armed-flight command authority (a separate,
    gated concern) — and its only gate by riding that lane is the WFB pairing
    key (a pairing-scope gate, not a flight-authorization gate).

    The bearer is the auxiliary lane the radio already runs (the drone's ``-p2``
    downlink and the ground station's ``-p3`` uplink) on its own channel of the
    shared aux multiplex, brought up on demand by the radio service. An earlier
    version of this docstring named the ``-p1`` control plane; that plane is
    fully occupied by the hop announce/ack exchange, its ports are reserved, and
    it carries no multiplexer, so nothing ever rode it.

    ``enabled`` is the master opt-in. Off by default: the whole channel is
    inert — the drone-side terminator acts on no config tunnel and the
    ground-side injector refuses every request. It mirrors onto the
    ``/etc/ados/tunnel-enabled`` marker the ``ados-tunnel-config`` unit gates
    on, so an un-opted node never even runs the unit.

    ``command_enabled`` opens config WRITES (``PUT /api/config``) over the
    radio. Off by default and NOT implied by opting the channel in: a config
    READ (``GET``) is served while writes are refused until an operator sets
    this for a bench-validated write lane, after a safety review.

    ``rx_port`` is the LOCAL loopback ingress the service binds. Frames do not
    land there off the air directly: each rig's aux plane consumer already holds
    the plane's own port and forwards this channel's frames on, resolving the
    same value from here. There is no egress port to configure — the drone
    negotiates its transmit ingress with the radio service, and the ground
    station writes to ``video.wfb.aux_tx_port``.
    """

    enabled: bool = False
    command_enabled: bool = False
    rx_port: int = Field(default=5820, ge=0, le=U16_MAX)


RadioGroupId = Literal["g1", "g2", "g3", "g4"]


class RadioAdapterMatch(BaseModel):
    """How a ``radio.adapters[]`` entry names a detected WFB adapter: by MAC
    address (case-insensitive) or by USB device path (``1-1.2``). Interface
    names are not accepted because they can swap between reboots."""

    mac: str | None = None
    usb_path: str | None = None


class RadioAdapterEntry(BaseModel):
    """One WFB adapter role assignment (``radio.adapters[]``).

    ``role`` is ``rxtx`` (receives and carries the transmit lanes), ``rx``
    (receives only), ``tx`` (transmits only), ``mesh`` (left out of WFB for
    the mesh carrier), ``survey`` (measures channel activity for the hop target
    on the userspace radio driver) or ``idle`` (left untouched). ``antenna`` is
    a free-form label surfaced per adapter. ``group`` puts the adapter on one
    radio group (``radio.groups[].id``); ``None`` pairs it automatically.
    """

    match: RadioAdapterMatch = RadioAdapterMatch()
    role: Literal["rxtx", "rx", "tx", "mesh", "survey", "idle"]
    antenna: str | None = None
    group: RadioGroupId | None = None


class RadioGroup(BaseModel):
    """One radio group of a ground station (``radio.groups[]``): a WFB channel
    and the adapters tuned to it. ``channel: null`` puts ``g1`` on the station's
    own channel, ``video.wfb.channel``; every other group needs one."""

    id: RadioGroupId
    channel: Literal[36, 40, 44, 48, 149, 153, 157, 161, 165] | None = None


def _default_radio_groups() -> list[RadioGroup]:
    channels = (("g1", None), ("g2", 153), ("g3", 161), ("g4", 165))
    return [RadioGroup(id=group, channel=channel) for group, channel in channels]


class RadioConfig(BaseModel):
    crsf: CrsfConfig = CrsfConfig()
    tunnel: TunnelConfig = TunnelConfig()
    # WFB adapter roles. Empty assigns them automatically: the first adapter
    # is rxtx and the rest rx, with the last left to the mesh carrier when the
    # node runs a mesh role. Adapters no entry matches receive.
    adapters: list[RadioAdapterEntry] = []
    # The channels a ground station can serve at once. How many run is decided
    # by its adapters: one group for every two, and at least one. While one runs
    # it is on ``video.wfb.channel`` and hops as configured there. When several
    # run each stays on its own channel here, 20 MHz wide, and hopping is off.
    # ``g1`` is the one drones pair on and stays on ``video.wfb.channel`` unless
    # it is given another here; a group left on that same channel does not run.
    groups: list[RadioGroup] = Field(default_factory=_default_radio_groups)

    @field_validator("groups")
    @classmethod
    def _one_group_per_channel(cls, groups: list[RadioGroup]) -> list[RadioGroup]:
        ids = [g.id for g in groups]
        channels = [g.channel for g in groups if g.channel is not None]
        if len(set(ids)) != len(ids):
            raise ValueError("radio.groups names a group twice")
        if len(set(channels)) != len(channels):
            raise ValueError("two radio groups cannot share a channel")
        if any(g.channel is None and g.id != "g1" for g in groups):
            raise ValueError("only radio group g1 can use the station's own channel")
        if groups and "g1" not in ids:
            raise ValueError("radio.groups needs g1, the group drones pair on")
        return groups
