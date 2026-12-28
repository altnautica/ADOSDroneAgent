"""Network configuration (hotspot, onboard adapters, regulatory)."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field

from ._bounds import I64_MAX, U8_MAX, U32_MAX

# The channels a hotspot may use: 2.4 GHz, and the two 5 GHz blocks that are not
# shared with radar. 6 GHz is left out on purpose: drones may not use it.
HotspotChannel = Literal[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13,
    36, 40, 44, 48,
    149, 153, 157, 161, 165,
]  # fmt: skip


class HotspotRadioConfig(BaseModel):
    """One radio of the hotspot. Every radio uses the hotspot's name and
    passphrase, so a client moves between them on its own."""

    id: str = Field(
        pattern=r"^[a-z0-9]{1,8}$",
        title="Name",
        description="1 to 8 lowercase letters and digits, different on every radio.",
    )
    match: str = Field(
        default="",
        title="Wi-Fi adapter",
        description=(
            "The adapter's MAC address or the USB port it is plugged into "
            "(1-1.2). Empty takes the next free adapter."
        ),
    )
    channel: HotspotChannel = Field(
        title="Channel",
        description="1 to 13, 36 to 48, or 149 to 165.",
    )
    # Narrowed to what the channel and the adapter allow; a 2.4 GHz channel is
    # always 20 MHz and 802.11n.
    width_mhz: Literal[20, 40, 80] = Field(default=80, title="Channel width (MHz)")
    standard: Literal["n", "ac", "ax"] = Field(default="ac", title="Wi-Fi standard")
    # The driver of the USB adapters the hotspot is built around has a table of
    # 20 entries, and what it keeps for itself leaves 13 for clients.
    max_stations: int = Field(
        default=13,
        ge=1,
        le=128,
        title="Most clients",
        description="One more is turned away and joins another radio.",
    )


class HotspotConfig(BaseModel):
    # Off by default. The most common operator setup is "SBC is already
    # on the home WiFi network" -- in that case auto-binding an
    # additional access point on the same wlan0 interface is at best
    # confusing (the box ends up with two IPs on one NIC) and at worst
    # blocks the home-WiFi association. Operators who genuinely need
    # the hotspot opt in via the Setup webapp's Network step or by
    # setting network.hotspot.enabled=true in /etc/ados/config.yaml.
    enabled: bool = False
    ssid: str = "ADOS-{device_id}"
    # WPA2 passphrase for the agent's access point. Empty by default, which
    # makes the agent generate a per-unit passphrase on first use and store it
    # 0600 at /etc/ados/ap-passphrase.
    #
    # This used to default to a single predictable string so an operator could
    # connect from a phone without reading a generated value off disk. That
    # convenience is no longer needed -- the generated value is shown on the
    # OLED access-point page, in the on-box console, and on the installer's
    # completion card -- and a configured value takes precedence over the
    # generated one, so a non-empty default silently disabled per-unit
    # generation and gave every unit ever shipped the same key.
    #
    # Set this in config.yaml only to pin a deliberate shared passphrase.
    password: str = ""
    # The radios to run the hotspot on. Empty is automatic: every Wi-Fi adapter
    # that can host one, except the long-range radio, the first on channel 36
    # and the second on 149. Adapters are named by MAC address or USB port
    # because interface names move between boots.
    # A plain default, not a factory: only that reaches the schema, where the
    # native readers take a missing key's value from.
    radios: list[HotspotRadioConfig] = Field(default=[], title="Hotspot radios")


class FleetRouterConfig(BaseModel):
    """An ordinary Wi-Fi router or access point the fleet's drones join. This
    ground station is on it by Ethernet. Its passphrase is not a setting: it is
    kept 0600 at /etc/ados/fleet-router-passphrase."""

    enabled: bool = Field(default=False, title="Use a fleet router")
    ssid: str = Field(
        default="",
        max_length=32,
        title="Wi-Fi name",
        description="The name the router broadcasts, 1 to 32 characters.",
    )
    interface: str = Field(
        default="",
        title="Wired port",
        description=(
            "The MAC address of the Ethernet port the router is on. Empty "
            "takes the only port that has an address."
        ),
    )


class MacPinConfig(BaseModel):
    # Auto-pin a stable MAC on an onboard adapter that has no efuse MAC and so
    # randomizes its address every boot (which churns the DHCP lease and the
    # box's IP). On by default: the auto path only writes a next-boot
    # systemd-networkd .link and never touches the live interface, so it cannot
    # drop a management link. The Rust installer step + supervisor reconciler
    # read this same field -- keep the default (true) in sync with them.
    enabled: bool = True
    # Re-tagging the LIVE interface (fixes the IP this session without a reboot)
    # drops any connection over that interface, so it stays opt-in.
    apply_live_allowed: bool = False
    # Operator overrides -> MAC, keyed by a stable adapter identity: the adapter
    # key "vvvv:pppp@<usb_path>" (one adapter in one port) or a bare "vvvv:pppp"
    # USB id (every adapter of that model). Interface names are not identities.
    overrides: dict[str, str] = {}


class WifiSelfHealConfig(BaseModel):
    # Reactive self-heal for the onboard management-WiFi data path. The radio
    # bring-up (global regulatory set + the injection adapter going into monitor
    # mode) can leave the onboard WiFi associated-but-dead: a strong link and a
    # valid IP yet no traffic (the gateway ARP never resolves). The supervisor
    # watchdog detects this and re-associates the connection so the box keeps a
    # working failover when its wired link is unplugged. On by default. It only
    # ever touches onboard managed WiFi, never the radio adapter or wired.
    enabled: bool = True
    # Consecutive failing checks before a re-association fires (a single failing
    # check can be a momentarily-busy gateway).
    fail_threshold: int = Field(default=2, ge=1, le=1000)
    # Quiet period after a heal, per connection, so a re-association in progress
    # is never re-fired on (anti-flap).
    cooldown_s: int = Field(default=60, ge=0, le=86_400)


class RegulatoryConfig(BaseModel):
    # Operating-region posture for the radio (WFB) and any long-range
    # link. This is the single operator knob that decides whether the
    # agent radiates out of the box or first verifies an operating region.
    #
    #   unrestricted (default): the radio brings up and transmits on the
    #     configured home channel at the hardware-bounded power budget
    #     without first verifying a regional domain. The operator is
    #     responsible for legal RF operation in their jurisdiction. The
    #     state is surfaced honestly (an "unrestricted" badge) on every
    #     status surface; it is never silent.
    #   region: the operator has pinned an operating region (an
    #     ISO 3166-1 alpha-2 country code in ``region``). The radio
    #     applies that region's channel set and per-channel power limit
    #     before transmitting, and refuses to radiate on a channel the
    #     region forbids.
    #
    # This setting governs only the LEGAL/regulatory cap. The power-budget
    # and brownout clamps (video.wfb.tx_power_dbm / tx_power_max_dbm and
    # the TX-power ramp) and the link-liveness checks are always in force
    # regardless of mode.
    mode: Literal["unrestricted", "region"] = "unrestricted"
    # ISO 3166-1 alpha-2 country code (uppercase, e.g. "US", "DE", "GB")
    # when ``mode`` is "region". None when unrestricted.
    region: str | None = None
    # Operator id recorded when the region/posture was chosen (audit).
    ack_operator: str | None = None
    # ISO-8601 timestamp recorded when the region/posture was chosen
    # (audit). Stored as a plain string.
    ack_at: str | None = None
    # The radio driver's per-rate PA calibration table: 0 (default) runs the
    # home channel at full driver power bounded by the software TX clamp, 1
    # applies the efuse per-rate table. Read by the installer and supervisor.
    tx_pwr_by_rate: int = Field(default=0, ge=0, le=U8_MAX)


class WatchdogConfig(BaseModel):
    # Arm the SoC hardware watchdog through systemd at install time. Off by
    # default; the installer reads it.
    enabled: bool = False


class _TickConfig(BaseModel):
    """A supervisor reconciler's switch and cadence: a fast tick for the first
    window after boot, then the steady tick."""

    enabled: bool = True
    tick_interval_s: int = Field(default=30, ge=0, le=I64_MAX)
    fast_initial_window_s: int = Field(default=60, ge=0, le=I64_MAX)
    fast_initial_tick_interval_s: int = Field(default=5, ge=0, le=I64_MAX)


class MgmtFailoverConfig(BaseModel):
    """Onboard-WiFi reach-back when the wired management link goes down."""

    enabled: bool = True
    down_debounce_s: int = Field(default=20, ge=0, le=I64_MAX)
    recover_debounce_s: int = Field(default=15, ge=0, le=I64_MAX)
    # Floor 1.
    tick_interval_s: int = Field(default=5, ge=0, le=I64_MAX)


class ManagementLinkGuardianConfig(_TickConfig):
    """Repairs a management link that stopped passing traffic."""

    fail_threshold: int = Field(default=2, ge=0, le=U32_MAX)
    repairs_per_window: int = Field(default=5, ge=0, le=U32_MAX)
    repair_window_s: int = Field(default=600, ge=0, le=I64_MAX)


class RegReconcilerConfig(_TickConfig):
    """Re-asserts the wanted global regulatory domain when it drifts."""

    # The wanted domain; unset falls back to `video.wfb.reg_domain`, then US.
    domain: str | None = None


class UsbRehomeConfig(BaseModel):
    """Rebinds a radio adapter on a slow USB port whose RF stays unverified."""

    enabled: bool = True
    cooldown_s: int = Field(default=60, ge=0, le=I64_MAX)
    healthy_reset_s: int = Field(default=120, ge=0, le=I64_MAX)
    tick_interval_s: int = Field(default=5, ge=0, le=I64_MAX)


class WifiPowersaveConfig(_TickConfig):
    """Keeps WiFi power saving off on the management adapter."""


class NetworkConfig(BaseModel):
    hotspot: HotspotConfig = HotspotConfig()
    fleet_router: FleetRouterConfig = FleetRouterConfig()
    mac_pin: MacPinConfig = MacPinConfig()
    wifi_selfheal: WifiSelfHealConfig = WifiSelfHealConfig()
    regulatory: RegulatoryConfig = RegulatoryConfig()
    watchdog: WatchdogConfig = WatchdogConfig()
    mgmt_failover: MgmtFailoverConfig = MgmtFailoverConfig()
    management_link_guardian: ManagementLinkGuardianConfig = (
        ManagementLinkGuardianConfig()
    )
    reg_reconciler: RegReconcilerConfig = RegReconcilerConfig()
    usb_rehome: UsbRehomeConfig = UsbRehomeConfig()
    wifi_powersave: WifiPowersaveConfig = WifiPowersaveConfig()
