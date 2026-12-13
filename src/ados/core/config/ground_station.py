"""Ground-station profile configuration (UI, WFB roles, mesh)."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field

from ados.core.paths import MESH_PSK_PATH

from ._bounds import U16_MAX
from ._hints import REBOOT, REBOOT_MODEL

# ground_station fields live in the Pydantic model so they validate,
# round-trip through save cycles, and show up in config dumps. An earlier
# layout wrote `paired_drone_id` and `paired_at` to `/etc/ados/config.yaml`
# by direct YAML manipulation while ADOSConfig had `extra="ignore"`, and
# `share_uplink` lived in a side-file at `/etc/ados/ground-station-ui.json`.
# The migrator in `load_config()` picks the legacy side-file value up once
# and preserves the file on disk.


class GroundStationUiConfig(BaseModel):
    """OLED + buttons + screens UI config for the ground-station profile.

    Pulled out of the legacy `/etc/ados/ground-station-ui.json` side-file
    into the Pydantic model so it round-trips through save cycles and is
    consumed live by the display service and the native input arbiter. The legacy file is
    migrated once at load time and preserved on disk for rollback.

    Field shapes are intentionally loose (`dict`) because the OLED, button
    mapping, and screen order schemas are still evolving. The REST handlers
    and services know the keys they care about.
    """

    model_config = REBOOT_MODEL

    oled: dict = Field(default_factory=dict)
    buttons: dict = Field(default_factory=dict)
    screens: dict = Field(default_factory=dict)


class KioskConfig(BaseModel):
    """HDMI kiosk (Chromium-under-cage) configuration.

    The single source of truth for the kiosk. The kiosk service reads
    ``enabled`` (stands down when false), ``resolution`` (``auto`` |
    ``720p`` | ``1080p``), ``target_url`` (the page it points the browser at)
    and ``minimal_layer`` (append ``?layer=minimal`` on low-RAM boards); the
    ``PUT /api/v1/ground-station/display`` write route and ``PUT /api/config``
    persist ``enabled`` / ``resolution`` / ``target_url`` here.

    ``enabled`` defaults on: an HDMI ground station shows the kiosk unless the
    operator turns it off.
    """

    model_config = REBOOT_MODEL

    enabled: bool = True
    resolution: str = "auto"
    target_url: str | None = None
    minimal_layer: bool = False


class WfbRelayConfig(BaseModel):
    """Relay-role WFB forwarder settings.

    On `relay` nodes, `wfb_rx -f` resolves the receiver via mDNS on the
    batman-adv interface and forwards fragments to its UDP listen port.
    """

    model_config = REBOOT_MODEL

    receiver_mdns_service: str = "_ados-receiver._tcp"
    receiver_port: int = Field(default=5800, ge=1, le=U16_MAX)


class WfbReceiverConfig(BaseModel):
    """Receiver-role WFB aggregator settings.

    On `receiver` nodes, `wfb_rx -a` listens on `listen_port` for relay
    forwards and FEC-combines them with a local adapter stream if
    `accept_local_nic` is true.
    """

    model_config = REBOOT_MODEL

    listen_port: int = Field(default=5800, ge=1, le=U16_MAX)
    accept_local_nic: bool = True


DisplayType = Literal["auto", "hdmi", "lcd", "none"]


class DisplayConfig(BaseModel):
    """Effective local-display primary path for the ground-station profile.

    ``type`` is the operator-set selection. ``auto`` lets the agent pick
    the strongest local renderer at runtime (HDMI > SPI LCD > none).
    Explicit values short-circuit detection: ``hdmi`` keeps the OLED /
    SPI LCD services from grabbing the panel on boards where the
    operator wants the Chromium kiosk to own the screen, ``lcd`` keeps
    the kiosk off boards that boot with both an HDMI sink and an SPI
    LCD wired, ``none`` disables all local-display services entirely
    (headless deployment).

    There is deliberately no ``detected_type`` field. One existed, documented
    as "populated by the heartbeat enrichment helper" — but no such helper was
    ever written, nothing assigned it, and it read ``null`` on every node
    forever while three places described it as live. A read-only field that is
    always null is a lying surface; what the agent actually detected belongs in
    runtime status, not in the config file the operator edits.
    """

    type: DisplayType = Field(default="auto", json_schema_extra=REBOOT)


class MeshConfig(BaseModel):
    """batman-adv local mesh transport settings.

    `carrier` is the L2 technology on the second USB WiFi dongle:
    802.11s (native mesh, preferred) or IBSS (ad-hoc, fallback for
    drivers without 802.11s) on a kernel-driven radio, or `raw` (raw
    injection on a radio driver adapter, no join, on `raw_channel`, or on
    the video link's adapter at `share_pct` when the mesh has none of its own).
    `mesh_id` and `shared_key_path` gate the deployment so two adjacent
    sites on the same channel stay isolated.
    `shared_key_path` defaults to a device-derived key written on first
    boot by the ``ados-batman`` bring-up (``ados-groundlink --mesh-bringup``),
    0o600, never logged.
    """

    model_config = REBOOT_MODEL

    interface_override: str | None = None
    carrier: Literal["802.11s", "ibss", "raw"] = "802.11s"
    mesh_id: str | None = None
    shared_key_path: str = MESH_PSK_PATH.as_posix()
    # 2.4 GHz channels 1-13 only: the mesh carrier has no 5 GHz frequency map,
    # so any other value would silently land on channel 1.
    channel: int = Field(default=1, ge=1, le=13)
    # 5 GHz channel of the raw carrier; the radio driver refuses one the
    # operating region does not permit.
    raw_channel: int = Field(default=36, ge=36, le=177)
    # Percent of each 50 ms cycle the raw carrier may transmit when it shares
    # the video link's adapter (a node with no adapter of its own for the mesh).
    share_pct: int = Field(default=20, ge=5, le=50)
    bat_iface: str = "bat0"


class GroundStationConfig(BaseModel):
    share_uplink: bool = Field(default=False, json_schema_extra=REBOOT)
    paired_drone_id: str | None = None
    paired_at: str | None = None  # iso timestamp
    ui: GroundStationUiConfig = Field(default_factory=GroundStationUiConfig)

    # distributed receive role. `direct` is the single-node path and runs
    # wfb_rx the way a standalone ground station does. `relay` forwards
    # WFB fragments to a receiver over batman-adv. `receiver` aggregates
    # fragments from the local NIC and from remote relays and publishes
    # the combined FEC-repaired stream for the mediamtx pipeline.
    role: Literal["direct", "relay", "receiver"] = Field(default="direct", json_schema_extra=REBOOT)
    # Whether this node should advertise its uplink as a batman-adv
    # gateway. `auto` lets the ``ados-batman`` bring-up
    # (``ados-groundlink --mesh-bringup``) decide based on actual uplink health.
    cloud_uplink: Literal["auto", "force_on", "force_off"] = Field(default="auto", json_schema_extra=REBOOT)
    wfb_relay: WfbRelayConfig = WfbRelayConfig()
    wfb_receiver: WfbReceiverConfig = WfbReceiverConfig()
    mesh: MeshConfig = MeshConfig()
    # Operator-set primary local-display path. The OLED service gates
    # its early startup on this value so a board with HDMI + SPI LCD
    # wired together can be steered to one renderer without ripping
    # cables. The heartbeat enrichment helper resolves the effective
    # type (probing HDMI / framebuffer when set to "auto") and ships it
    # to Mission Control under ``displayType``.
    display: DisplayConfig = Field(default_factory=DisplayConfig)
    # HDMI kiosk config: the page the Chromium-under-cage kiosk points at plus
    # its render/display knobs. The kiosk service reads target_url + minimal_layer
    # here, and the display write route + PUT /api/config persist here, so the
    # kiosk config lives in exactly one place.
    kiosk: KioskConfig = Field(default_factory=KioskConfig)
