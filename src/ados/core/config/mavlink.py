"""MAVLink endpoint + serial configuration."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field, model_validator

from ._bounds import U8_MAX, U16_MAX
from ._hints import REBOOT_MODEL


class EndpointConfig(BaseModel):
    type: str = "websocket"
    # IPv4 wildcard. The agent's network entry points (REST + MAVLink WS)
    # bind explicit dual-stack sockets at startup via a helper that
    # creates one AF_INET listener AND one AF_INET6 listener, so the
    # `host` here is interpreted as the IPv4 bind address. The IPv6
    # leg is added implicitly by the dual-bind helper. Binding to "::"
    # alone is unreliable across kernels (uvicorn's IPv6-only fallback
    # left IPv4 unreachable on the bench Pi).
    host: str = "0.0.0.0"
    port: int = Field(default=8765, ge=0, le=U16_MAX)
    enabled: bool = True


class MavlinkConfig(BaseModel):
    # The router reads its FC transport when it starts.
    model_config = REBOOT_MODEL

    # FC transport class the operator picked, surfaced as `fc_source` on the
    # status snapshot so the GCS/setup picker reflects the live choice:
    #   - `auto`   — discover + baud-probe any candidate serial port (the default)
    #   - `serial` — use the configured `serial_port` + `baud_rate`
    #   - `udp`/`tcp` — a network transport, with host:port carried in
    #     `serial_port` as `udp:host:port` / `tcp:host:port`
    # Default `auto` so an un-upgraded config behaves exactly as before.
    source: Literal["auto", "serial", "udp", "tcp"] = "auto"
    serial_port: str = ""
    baud_rate: int = Field(default=57600, ge=1200, le=3_000_000)
    system_id: int = Field(default=1, ge=1, le=U8_MAX)
    component_id: int = Field(default=191, ge=1, le=U8_MAX)
    # The default is also published in the schema (a factory default is not),
    # so a native reader of this slice can check its own default against it.
    endpoints: list[EndpointConfig] = Field(
        default_factory=lambda: [
            EndpointConfig(type="websocket", port=8765, enabled=True),
        ],
        json_schema_extra={
            "default": [
                {"enabled": True, "host": "0.0.0.0", "port": 8765, "type": "websocket"},
            ],
        },
    )
    # When true, the raw MAVLink WebSocket proxy rejects an off-box connection
    # from a paired agent that presents no valid pairing key (the on-box and
    # unpaired paths stay open). The native router reads this same key from the
    # written config; declaring it here keeps it from being stripped on a config
    # rewrite and lets it be set through the authenticated config surface.
    #
    # On, matching the router's own default. This declaration is not advisory:
    # persisting the config dumps every field, defaults included, so whatever
    # is written here becomes an explicit value in the node's file and an
    # explicit value beats the router's default. Declaring the opposite of the
    # router therefore does not merely disagree on paper -- the next config
    # write silently pins every node to the losing side, and the migration that
    # removes the stale recorded value is undone by the write that follows it.
    ws_proxy_enforce_auth: bool = True
    # When true, the raw byte-stream proxies (TCP 5760, UDP 14550) refuse a
    # peer that is neither on-box nor (while unpaired) a first-boot lifeline,
    # unless `raw_proxy_lan_access` opens them.
    #
    # On. The raw edges have no credential channel at all -- no handshake, no
    # headers -- so every off-box, non-lifeline peer is unauthorized, and
    # serving it anyway hands flight-controller write to any host on the LAN
    # of a never-paired node. Declared here for the same reason as the flag
    # above: the router reads it, and a key this model does not declare is
    # stripped from the file on the next config write.
    raw_proxy_enforce_auth: bool = True
    # When true, the raw byte-stream proxies serve off-box peers that cannot
    # authenticate (a desktop ground station on the LAN). Off: those edges
    # carry no credential, so serving them to the LAN hands flight control to
    # any host on it; closed, they serve on-box callers and an unpaired node's
    # lifelines only. Declared for the same reason as the flags above.
    raw_proxy_lan_access: bool = False
    # When true, a client the router could not authenticate is refused the
    # aux-radio uplink instead of being recorded and relayed anyway.
    #
    # Off. The uplink fallback is taken only on a node with no local flight
    # controller, i.e. a ground station relaying a drone that may be airborne,
    # so a refusal lands mid-flight on the operator's screen rather than at
    # install time. The relay's own declared forwarding is exempt from this
    # flag in every case, or remote piloting of a relayed drone stops working.
    aux_uplink_enforce_origin: bool = False
    # Whether the legacy `REQUEST_DATA_STREAM` group requests are sent alongside
    # the modern `SET_MESSAGE_INTERVAL` per-message requests on every stream
    # refresh. OFF by default: measured MAVLink ingest on ArduPilot was 66.5
    # frames/s against the 29 Hz the interval requests sum to, which is consistent
    # with the firmware honoring BOTH paths and streaming roughly twice the
    # telemetry that was asked for — on a radio link whose airtime is the binding
    # constraint for a fleet. The legacy path is the ONLY one iNav / Betaflight /
    # pre-4.1 ArduPilot honor, so it stays a flag rather than a deletion: if a
    # firmware's ingest collapses instead of halving, setting this true is the
    # rollback. Read by the native router, which owns the FC link.
    legacy_stream_request: bool = False
    # Gate plugin FC writes on the pilot-in-command arbiter's verdict. The
    # arbiter runs on a ground station only, so a drone write that turns this
    # on is refused; the installer turns it on for ground stations.
    injector_arbitration: bool = False
    # Adopt the fleet slot's system id onto the flight controller when the
    # ground station reports a collision. Read by the control front.
    adopt_slot_system_id: bool = False
    # Deliver flight-controller frames addressed to one system id only to the
    # endpoint that owns it, instead of to every client.
    route_aware: bool = False
    # Also write a ground station's FOLLOW_TARGET (the operator's shared phone
    # position) to the flight controller, for its own Follow mode. Off, it
    # reaches only the plugin bus. Read by the native router.
    follow_target_to_fc: bool = False
    # Sign agent-originated frames with an agent-held MAVLink 2 signing key.
    agent_signing: bool = False

    @model_validator(mode="before")
    @classmethod
    def _drop_legacy_signing(cls, values):
        """Strip legacy mavlink.signing block from old config files.

        The prior SigningConfig scaffolding never held a live key and is
        now removed. MAVLink message signing is owned by the GCS browser;
        the agent does not persist key material.
        """
        if isinstance(values, dict) and "signing" in values:
            values.pop("signing", None)
        return values
