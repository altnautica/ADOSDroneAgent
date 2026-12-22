"""WFB-ng radio link configuration."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field, model_validator

from ._bounds import I64_MAX, U8_MAX, U16_MAX


class PairRearmConfig(BaseModel):
    """Re-arm of the auto-pair window when a paired link stays dead.

    Read by the supervisor's pair-proof machine and the pair write route.
    """

    enabled: bool = True
    # Seconds the link must stay unproven before the window re-arms (floor 1).
    confirm_hold_s: int = Field(default=600, ge=0, le=I64_MAX)
    # Seconds between two re-arms.
    cooldown_s: int = Field(default=1800, ge=0, le=I64_MAX)
    # Oldest link-stats sample, in seconds, still counted as live (floor 1).
    stats_fresh_ceiling_s: int = Field(default=30, ge=0, le=I64_MAX)


class WfbAirRelayConfig(BaseModel):
    """The airborne relay (`role: relay`): forwards the link of the drone in
    fleet slot `upstream_slot` from `upstream_channel` (on `upstream_adapter`)
    to `downstream_channel` (on `downstream_adapter`) and the ground's uplink
    back, without FEC decode. With one adapter it repeats on the upstream
    channel. Adapters are USB paths or `auto`."""

    upstream_slot: int = Field(default=1, ge=1, le=U8_MAX)
    upstream_adapter: str = "auto"
    upstream_channel: int = Field(default=149, ge=0, le=U8_MAX)
    downstream_adapter: str = "auto"
    downstream_channel: int = Field(default=161, ge=0, le=U8_MAX)
    mcs: int = Field(default=1, ge=0, le=9)


class WfbConfig(BaseModel):
    interface: str = ""
    # Fleet this node belongs to. Every node that must hear every other
    # node shares it. 1..65535; 0 is reserved as "unprovisioned" and is
    # rejected at radio load time. Combined with fleet_slot it fills the
    # wfb-ng 24-bit link_id space exactly (link_id = fleet_id << 8 |
    # fleet_slot), so two fleets can share one channel with no
    # channel_id collision.
    fleet_id: int = Field(default=1, ge=0, le=U16_MAX)
    # This node's slot within the fleet. 0 = ground station, 1..24 =
    # drones. Every drone's slot MUST be unique within a fleet: two
    # transmitters sharing a channel_id re-init each other's FEC decoder
    # about once a second, which presents as unexplained link loss.
    # Issued by the ground station's fleet registry at pair time and
    # written into this config; never negotiated at runtime.
    fleet_slot: int = Field(default=0, ge=0, le=U8_MAX)
    # Home / rendezvous channel. Both drone and ground start here and
    # return here on link loss, so the two sides deterministically meet
    # before any hopping. 149 (U-NII-3) is non-DFS and enabled under
    # essentially every regulatory domain, unlike U-NII-1 (36-48) which
    # many domains disable for injection.
    channel: int = Field(default=149, ge=1, le=196)
    # Regulatory domain applied via ``iw reg set`` on both rigs BEFORE the
    # radio comes up in monitor mode, so the drone and ground enable the
    # same channel set at usable TX power. Defaults to a domain that
    # permits the home channel (149, U-NII-3 / 5745 MHz, non-DFS) at full
    # power; the kernel's startup domain (or a country IE pushed by an
    # associated management WiFi) can otherwise forbid 5745 and cap TX to
    # the -100 dBm "not permitted" sentinel. Operators in a region where
    # this channel needs a different code set their own (e.g.
    # ``video.wfb.reg_domain: 'DE'``); the kernel then maps whatever that
    # domain allows. A None/empty value falls back to the same default.
    reg_domain: str | None = "US"
    # TX power in dBm. RTL8812EU + USB host VBUS topology browns out
    # the dongle above ~18 dBm sustained. Default is the floor for
    # bench bring-up; raise via PUT /api/wfb/tx-power once the link is
    # validated. Hard ceiling is enforced at validation time.
    tx_power_dbm: int = Field(default=5, ge=1, le=30)
    tx_power_max_dbm: int = Field(default=15, ge=1, le=30)
    # MCS index passed to wfb_tx -M. Default 1 (low-bitrate, robust).
    # Distinct from tx_power_dbm — earlier code conflated the two.
    mcs_index: int = Field(default=1, ge=0, le=11)
    # Power-supply topology hint for the WFB radio. Drives the brownout
    # warning in GCS/LCD. host_vbus = USB-A VBUS straight to dongle
    # VDD5.0 (default; what most bench rigs do). powered_hub = external
    # 5 V hub between SBC and dongle. external_5v = dongle has its own
    # 5 V rail wired directly.
    topology: Literal["host_vbus", "powered_hub", "external_5v"] = "host_vbus"
    fec_k: int = Field(default=8, ge=1, le=32)
    fec_n: int = Field(default=12, ge=1, le=32)
    # Frequency-band whitelist used by ``select_quietest_channel`` when
    # ``auto_channel_enabled`` is true and for post-link hop candidates.
    # Default U-NII-3 (5745-5825, channels 149-165): non-DFS and enabled
    # under essentially every regulatory domain, so a drone and ground
    # with mismatched regdomains still share a usable channel set. U-NII-1
    # (36-48) is often quieter but many domains disable it for injection
    # (the kernel rejects the channel with -22), which strands a ground
    # station that cannot follow the drone there. ``all`` considers every
    # standard channel without a band filter.
    band: Literal["u-nii-1", "u-nii-3", "all"] = "u-nii-3"
    # When true, the agent scans the configured band on every fresh
    # bind and writes the quietest channel into the persisted config
    # before bringing wfb_tx / wfb_rx up. Default false: the rig stays
    # on the home ``channel`` so the drone and ground deterministically
    # rendezvous there before any hopping. Scanning-and-relocating at
    # bind is what let the two sides pick different channels and never
    # meet. The scan is an `iw scan` round-trip (~1-3 s), at bind time
    # only, never on the steady-state link health tick.
    auto_channel_enabled: bool = False
    # When true, the agent's auto_pair supervisor opens a local bind
    # window on first boot and pairs to whichever unpaired peer responds
    # first on the radio. Flips to false the moment a pair lands so the
    # rig does not silently re-bind to another device after an unpair.
    # Re-enabling requires explicit operator action (REST / CLI / GCS).
    auto_pair_enabled: bool = True
    # Peer device-id and pair timestamp persist on both profiles (drone
    # holds the GS device-id, GS holds the drone device-id). The
    # ground-station-side fields under ground_station.paired_drone_id
    # remain for backward compat with field rigs running older configs;
    # the canonical surface for fresh installs is here.
    paired_with_device_id: str | None = None
    paired_at: str | None = None  # iso timestamp
    # Splice the SEI latency probe into the encode→publish byte path.
    #
    # OFF by default, and the default here MUST stay in step with the service
    # that implements it: `ados-video` reads this key through
    # `crates/ados-video/src/config.rs` (`WfbVideoConfig::sei_latency`, a
    # `#[serde(default)]` bool ⇒ false). This model used to default it True,
    # so on every node with no explicit key the settings surface and
    # `GET /api/config` advertised the probe as ON while the encoder ran
    # without it and `/api/video/latency` correctly answered
    # `{"latency_ms": null, "source": "unavailable"}` — two surfaces
    # disagreeing about a capability, with the wrong one being the one an
    # operator reads.
    #
    # It is off rather than on because it is not free: the injector is a
    # Python stage spliced INTO the byte path (a 4 KB chunk ≈ 8 ms at 4 Mbps)
    # and what it measures is publish-side stamp-to-readback on this node, not
    # glass-to-glass. It belongs on a bench profile, enabled deliberately:
    #   curl -X PUT localhost:8080/api/config -H 'Content-Type: application/json' \
    #        -d '{"key": "video.wfb.sei_latency", "value": true}'
    #   sudo systemctl restart ados-video
    sei_latency: bool = False
    # Operator-facing radio link preset. The WfbManager reads this at
    # startup and overrides mcs_index / fec_k / fec_n with the preset
    # values. Lets a bench operator widen the link without remembering
    # the right K/N/MCS combinations.
    #
    #   conservative (default): MCS=1, FEC=8/12. Low TX power, noisy
    #     bench, 200m range. Safe under host_vbus topology.
    #   balanced: MCS=3, FEC=8/12. Good outdoor link, 500m+, headroom
    #     for RSSI swings. Recommended once topology is powered_hub.
    #   aggressive: MCS=5, FEC=8/10. Excellent SNR, close-in, max
    #     throughput. Will drop the link on a noisy channel.
    #
    # When the preset is left at the default "conservative", the
    # manager respects whatever values are explicitly set on
    # mcs_index / fec_k / fec_n above (so an existing rig with custom
    # values is unaffected by adding the preset field).
    wfb_link_preset: Literal[
        "conservative", "balanced", "aggressive"
    ] = "conservative"
    # Closed-loop adaptive bitrate + FEC + MCS controller. When true, a
    # 1 Hz background controller watches the link quality monitor and
    # drives two ladders: a four-tier bitrate/FEC ladder
    # (4 Mbps/8-12 -> 3 Mbps/8-14 -> 2 Mbps/8-16 -> 1.2 Mbps/4-12) on
    # packet loss + RSSI hysteresis, and a five-rung MCS ladder on
    # measured SNR. Each rung's bitrate is applied to the video encoder
    # as a ceiling, so a degrading link emits FEWER on-air bytes.
    # Changes go to the RUNNING wfb_tx over its wfb-ng 24.08 management
    # socket (bound with -C), so the routine case costs no pipeline
    # blackout; the historical kill-and-respawn (~1-2 s of blackout) is
    # only the fallback when that socket does not answer. The controller
    # still paces itself so the link can settle before the next decision.
    # Default on: a drone-only rig with no received-side stats holds
    # the rung (cold-start guard), so it is inert until a ground
    # station is present. Pin a manual tier via REST or GCS to disable.
    adaptive_bitrate_enabled: bool = True
    # Cap on the top rung the adaptive MCS ladder may select. The ladder
    # is SNR >= 30 dB -> MCS 5, >= 24 -> 4, >= 21 -> 3, >= 15 -> 2, else
    # MCS 1, holding ~10 dB of margin over each rung's required SNR.
    # Range 1..5; values outside are clamped at radio load time.
    #
    # Default 3, not the ladder's ceiling of 5, on purpose: the rung
    # table is arithmetic from standard 802.11n required-SNR figures,
    # not a measurement of the vendored rtl8812eu driver, and OpenIPC's
    # adaptive-link (the working production reference for this loop)
    # ships a profile table that tops out at MCS 2 in the field.
    # Anything above 3 is bench-only until an MCS characterisation sweep
    # measures which rungs this driver actually applies and holds.
    adaptive_mcs_max: int = Field(default=3, ge=0, le=U8_MAX)
    # Periodic + reactive coordinated frequency hopping. Operator
    # picks a band (the existing `band` field above) and the agent
    # autonomously moves the WFB-ng link to the quietest channel
    # inside that band on a periodic timer or when the link
    # degrades. Drone-side broadcasts an authenticated
    # HopAnnounce on the reserved control port; GS-side listens
    # and flips synchronously. Self-gating: the drone only flips
    # after it sees a peer ACK, so a half-upgraded pair does not
    # silently lose its link. Default on — the operator does not
    # need to think about channel selection. Disable to pin the
    # link to a fixed channel.
    auto_hop_enabled: bool = True
    # Period in seconds between routine "is there a quieter
    # channel?" rescans. Tuned for the bench: 60 s feels invisible
    # to the operator (one ~300 ms freeze per minute of flight)
    # without sitting on a degraded channel for too long.
    hop_period_seconds: int = Field(default=60, ge=5, le=3600)
    # Reactive hop thresholds. The supervisor triggers an
    # off-schedule migration when the live link quality sample
    # crosses either threshold AND the link has been stable on
    # the current channel for at least 30 s.
    hop_loss_threshold_percent: float = Field(default=10.0, ge=0, le=100)
    hop_rssi_threshold_dbm: float = Field(default=-75.0, ge=-100, le=0)
    # Rotate to a quieter channel on a timer as well as on degradation.
    periodic_hop_enabled: bool = False
    # Refuse to bring the link up on a channel the regulatory domain does not
    # permit at usable power, instead of transmitting anyway.
    reg_gate_strict: bool = True
    # Allow DFS channels as hop candidates.
    dfs_allowed: bool = False
    # Channel both sides return to on link loss; unset means `channel`.
    rendezvous_channel: int | None = Field(default=None, ge=0, le=U8_MAX)
    # Radio backend: `auto` (the userspace USB backend when the radio driver
    # daemon offers a free adapter, else kernel monitor mode), `kernel` or
    # `userspace`. An unknown value resolves to `auto`.
    backend: str = "auto"
    # Userspace backend: the adapter's USB topology path, or `auto` for the
    # first free one. `interface` applies to the kernel backend only.
    adapter: str = "auto"
    # Userspace backend: the data-plane channel width in MHz, 5, 10, 20 or 40.
    # 40 is used toward a peer only while both ends advertise it and the
    # channel has a 40 MHz partner; 5 and 10 load the narrowband firmware, so
    # both ends must match. Any other value runs 20.
    width_mhz: int = Field(default=20, ge=0, le=U8_MAX)
    # Userspace backend: transmit without clear-channel assessment.
    cca_disabled: bool = True
    # Userspace backend: `coordinated` hops by announce and acknowledgement on
    # link trouble; `keyed` walks `hop_set` one channel per `hop_slot_ms` slot in
    # a keyed order once both ends advertise it, else stays coordinated.
    hop_mode: str = "coordinated"
    # Keyed hopping channel set and slot length; both ends must match. A set
    # without the rendezvous channel is refused. The default leaves out 153 and
    # 161, whose retunes are too slow for short slots.
    hop_set: list[int] = Field(default=[149, 157, 165])
    hop_slot_ms: int = Field(default=20, ge=0, le=U16_MAX)
    # Userspace backend: `endpoint` carries this drone's own link; `relay`
    # carries another drone's link instead, per `relay`.
    role: Literal["endpoint", "relay"] = "endpoint"
    relay: WfbAirRelayConfig = Field(default_factory=lambda: WfbAirRelayConfig())
    # Auxiliary low-rate MAVLink/status link carried beside video.
    aux_enable: bool = True
    aux_tx_port: int = Field(default=5602, ge=0, le=U16_MAX)
    aux_rx_port: int = Field(default=5603, ge=0, le=U16_MAX)
    aux_fec_k: int = Field(default=1, ge=0, le=U8_MAX)
    aux_fec_n: int = Field(default=2, ge=0, le=U8_MAX)
    # MCS of the aux link; unset means `mcs_index`.
    aux_mcs_index: int | None = Field(default=None, ge=0, le=U8_MAX)
    # Status and identity frames the cloud relay publishes over the aux link.
    aux_status_enabled: bool = True
    aux_status_interval_s: float = 1.0
    aux_identity_interval_s: float = 10.0
    pair_rearm: PairRearmConfig = PairRearmConfig()

    @model_validator(mode="before")
    @classmethod
    def _migrate_legacy_tx_power(cls, values):
        """Bridge the old `tx_power` YAML field to `tx_power_dbm`.

        Earlier releases shipped `tx_power: 25` but fed the value to
        `wfb_tx -M`, which is the MCS index, not radio power. Real TX
        power was never set; the dongle ran at driver default (often
        17-20 dBm, the brownout band on host-VBUS topology). The legacy
        value is therefore meaningless and is dropped, not migrated.
        Operators get the new safe default unless they have already
        written `tx_power_dbm` explicitly.
        """
        if not isinstance(values, dict):
            return values
        if "tx_power" in values and "tx_power_dbm" not in values:
            values.pop("tx_power", None)
        elif "tx_power" in values:
            # Both present — drop the legacy alias, keep the new field.
            values.pop("tx_power", None)
        return values

    @model_validator(mode="after")
    def _clamp_tx_power(self):
        if self.tx_power_dbm > self.tx_power_max_dbm:
            self.tx_power_dbm = self.tx_power_max_dbm
        if self.tx_power_dbm < 1:
            self.tx_power_dbm = 1
        return self
