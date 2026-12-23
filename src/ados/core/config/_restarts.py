"""Settings that are not in use as soon as they are saved.

One table drives the schema marks the settings surfaces read (the schema
emitter applies it, ``scripts/emit_config_schema.py``):

* ``"x-reboot": true``: a change is saved now and takes effect after a restart;
* ``"x-restart": [units]``: restarting these units applies it. Each surface
  restarts the ones its node runs (``GET /api/services`` lists them) through
  ``POST /api/services/{name}/restart``. Absent, no single unit applies the
  change and the node has to restart;
* ``"x-upgrade": true``: only the installer reads it, so the change takes effect
  at the next install or upgrade and no restart applies it.

A path names one setting or a whole block; a block marks every setting under it
except the ones listed in :data:`LIVE`. A setting that is in neither place is
read again while its service runs, or a config write applies it itself
(``crates/ados-config/src/side_effects.rs``). Add a row only for a value its
service holds from start to stop, and name the reader.
"""

from __future__ import annotations

RADIO = ("ados-wfb", "ados-wfb-rx")

# No single unit: the supervisor holds the value, or several services do and
# one of them cannot be restarted on its own.
NODE: tuple[str, ...] = ()

# Paths inside a block below that are read again while the service runs.
LIVE: tuple[str, ...] = (
    # The flight-controller identity reconciler, every pass.
    "mavlink.adopt_slot_system_id",
    # The camera recovery loop, every tick.
    "video.camera.expected",
    # The model download routes, per request.
    "vision.models_cache_max_mb",
    "vision.registry_url",
)

# Read by the installer alone, which writes what the node runs from it.
UPGRADES: tuple[str, ...] = (
    # The marker the GPIO service's unit is gated on.
    "hardware.gpio_out_enabled",
    # The systemd hardware watchdog drop-in.
    "network.watchdog.enabled",
    # The kernel command line.
    "video.usb_recovery.cold_boot_enum_aid",
)

# A path listed on its own wins over the block that holds it.
RESTARTS: tuple[tuple[tuple[str, ...], tuple[str, ...]], ...] = (
    # The supervisor resolves the profile and its unit set once, at start.
    (NODE, ("agent.profile", "agent.headless", "ground_station.role")),
    # `MavlinkConfig::load`, once in the router's start.
    (("ados-mavlink",), ("mavlink",)),
    # The plugin host arms its own gate from the same key, at its start.
    (("ados-mavlink", "ados-plugin-host"), ("mavlink.injector_arbitration",)),
    # `AgentVideoConfig::load_from` and `CameraConfig::load_from`, once in the
    # video service's start.
    (
        ("ados-video",),
        (
            "video.mode",
            "video.profile",
            "video.camera",
            "video.recording",
            "video.wfb.sei_latency",
        ),
    ),
    # The video service writes the frame tap and the vision engine reads it.
    (("ados-video", "ados-vision"), ("video.vision",)),
    # `WfbConfig::load_from`, once in the radio service's start. The fleet
    # address is left out: the agent restarts the radio for it on its own.
    (
        RADIO,
        (
            "video.wfb.adapter",
            "video.wfb.adaptive_bitrate_enabled",
            "video.wfb.adaptive_mcs_max",
            "video.wfb.auto_hop_enabled",
            "video.wfb.aux_enable",
            "video.wfb.aux_fec_k",
            "video.wfb.aux_fec_n",
            "video.wfb.aux_mcs_index",
            "video.wfb.band",
            "video.wfb.cca_disabled",
            "video.wfb.channel",
            "video.wfb.dfs_allowed",
            "video.wfb.fec_k",
            "video.wfb.fec_n",
            "video.wfb.hop_loss_threshold_percent",
            "video.wfb.hop_mode",
            "video.wfb.hop_period_seconds",
            "video.wfb.hop_rssi_threshold_dbm",
            "video.wfb.hop_set",
            "video.wfb.hop_slot_ms",
            "video.wfb.interface",
            "video.wfb.mcs_index",
            "video.wfb.periodic_hop_enabled",
            "video.wfb.reg_domain",
            "video.wfb.reg_gate_strict",
            "video.wfb.relay",
            "video.wfb.rendezvous_channel",
            "video.wfb.role",
            "video.wfb.topology",
            "video.wfb.tx_power_dbm",
            "video.wfb.tx_power_max_dbm",
            "video.wfb.wfb_link_preset",
            "video.wfb.width_mhz",
            # The adapter plan is made when the radio comes up.
            "radio.adapters",
            # `Posture::load`, once in the radio service's start.
            "network.regulatory.mode",
            "network.regulatory.region",
        ),
    ),
    # The supervisor gates the radio driver, publishes the aux status frames
    # and writes the driver options from these, once at its start; the aux
    # ports are held by the router, the radio, the tunnel and the control front.
    (
        NODE,
        (
            "video.wfb.backend",
            "video.wfb.aux_status_enabled",
            "video.wfb.aux_status_interval_s",
            "video.wfb.aux_identity_interval_s",
            "video.wfb.aux_tx_port",
            "video.wfb.aux_rx_port",
            "network.regulatory.tx_pwr_by_rate",
        ),
    ),
    # The uplink daemon renders the access point from these at its start. The
    # on/off switch is applied by the config write.
    (
        ("ados-uplink-router",),
        (
            "network.hotspot.ssid",
            "network.hotspot.password",
            "network.hotspot.channel",
            "network.hotspot.interface",
        ),
    ),
    # `VisionConfig::load_from`, once in the vision engine's start. The
    # inference sidecar beside it follows the backend.
    (("ados-vision",), ("vision",)),
    (("ados-vision", "ados-vision-rknn"), ("vision.backend",)),
    # `Settings::load`, once in the pilot's start; the router holds the control
    # mode it falls back to.
    (("ados-pilot",), ("pilot", "control.rc_ados_position")),
    (("ados-mavlink", "ados-pilot"), ("control.mode",)),
    # `GnssConfig::load_from` and the clock service's section, once each.
    (("ados-gnss",), ("gnss",)),
    (("ados-clock",), ("clock",)),
    # The mesh bring-up and the relay and receiver roles read their block when
    # their unit starts.
    (
        ("ados-batman", "ados-wfb-relay", "ados-wfb-receiver"),
        ("ground_station.mesh", "ground_station.cloud_uplink"),
    ),
    (
        ("ados-wfb-relay", "ados-wfb-receiver"),
        ("ground_station.wfb_relay.receiver_mdns_service",),
    ),
    (("ados-wfb-relay",), ("ground_station.wfb_relay.receiver_port",)),
    (("ados-wfb-receiver",), ("ground_station.wfb_receiver",)),
    # The kiosk opens its page and reads which renderer owns the display once;
    # it watches its on/off switch and the resolution.
    (
        ("ados-kiosk",),
        (
            "ground_station.kiosk.target_url",
            "ground_station.kiosk.minimal_layer",
            "ground_station.display.type",
        ),
    ),
    # The residual API opens the pairing file at its start.
    (("ados-api",), ("pairing.state_path",)),
    # Every service reads these at its own start.
    (NODE, ("logging.level", "logging.store.enabled", "simulation")),
)

__all__ = ["LIVE", "RESTARTS", "UPGRADES"]
