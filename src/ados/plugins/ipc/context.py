"""PluginContext and its capability-gated facades.

This is the public surface plugin authors program against. Each
property on :class:`PluginContext` is a thin facade backed by an IPC
call to the supervisor. Capability checks happen on the supervisor
side; the facades just shape arguments and decode responses.

Separated from :mod:`ados.plugins.ipc_client` so that module stays
the wire-level client; it re-exports :class:`PluginContext`.
"""

from __future__ import annotations

import fnmatch
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any

from ados.core.logging import get_logger
from ados.plugins.ipc._device_clients import VideoClient

if TYPE_CHECKING:
    from ados.plugins.ipc_client import PluginIpcClient
    from ados.sdk.vision import VisionClient


def _matches(pattern: str, topic: str) -> bool:
    """Glob match on the topic. Wildcards behave like ``mavlink.*``."""
    return fnmatch.fnmatchcase(topic, pattern)


# ---------------------------------------------------------------------
# Facades
# ---------------------------------------------------------------------


class EventsClient:
    """``ctx.events`` facade: publish to and subscribe on the host event bus."""

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def publish(self, topic: str, payload: dict | None = None) -> int:
        return await self._ipc.event_publish(topic, payload or {})

    async def subscribe(
        self,
        topic_pattern: str,
        callback: Callable[[dict], Awaitable[None] | None],
    ) -> None:
        await self._ipc.event_subscribe(topic_pattern, callback)


class MavlinkClient:
    """``ctx.mavlink`` facade: MAVLink read and write through the host's
    router, gated by ``mavlink.read`` / ``mavlink.write`` and the component
    reservations."""

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def send(
        self, msg_bytes: bytes, component_id: int | None = None
    ) -> dict:
        return await self._ipc.mavlink_send(
            msg_bytes, component_id=component_id
        )

    async def subscribe(
        self,
        msg_name: str,
        callback: Callable[[dict], Awaitable[None] | None],
    ) -> None:
        await self._ipc.mavlink_subscribe(msg_name, callback)

    async def register_component(self, comp_id: int, kind: str) -> dict:
        return await self._ipc.mavlink_register_component(comp_id, kind)


class MspClient:
    """``ctx.msp`` facade: the raw MSP byte plane to a Betaflight / iNav /
    KISS flight controller.

    Frames are built and parsed with :mod:`ados.plugins.msp`; the host moves
    bytes only. ``send`` is gated by ``msp.write`` and ``subscribe`` by
    ``msp.read``. A subscription callback receives ``{bytes, timestamp_ms}``
    for every chunk the FC sends (MSP has no per-message topic).
    """

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def send(self, msg_bytes: bytes) -> dict:
        return await self._ipc.msp_send(msg_bytes)

    async def subscribe(
        self, callback: Callable[[dict], Awaitable[None] | None]
    ) -> None:
        await self._ipc.msp_subscribe(callback)


class ButtonClient:
    """``ctx.buttons`` facade.

    A node plugin that drives an on-device workflow from the front panel — a
    field operator with no screen and no GCS — needs the presses, not the pins.
    The host owns the bus and the short/long decode; this only arms the push
    stream and hands each press to the callback, so a plugin never re-implements
    debounce or the action mapping and so cannot drift from what the panel's own
    UI thinks a press means.

    Read-only and non-exclusive: several consumers watch the same bus, so
    subscribing observes presses without consuming or remapping them.
    """

    def __init__(self, ipc: Any) -> None:
        self._ipc = ipc

    async def subscribe(
        self, callback: Callable[[dict], Awaitable[None] | None]
    ) -> dict:
        """Receive every front-panel press.

        The callback gets ``{pin, kind, action, timestamp_ms}``. ``kind`` is
        ``"short"`` or ``"long"``; ``action`` is the host's configured action name
        for that button, or ``None`` when it is unmapped — an unmapped button is
        still delivered, so a plugin can bind one the operator has not assigned.

        A board with no front panel simply never fires the callback. That is the
        resting state, not an error, so this does not raise on a node without
        buttons.
        """
        self._ipc.register_button_callback(callback)
        return await self._ipc.button_subscribe()


class FlightClient:
    """``ctx.flight`` facade.

    A flight-behavior plugin (e.g. Follow Me, Orbit) commands the vehicle in
    guided mode through a scoped setpoint sender rather than raw MAVLink writes,
    so the host can gate the flight-command surface with a single capability
    (``flight.guided_setpoint``). The host forwards the setpoint to the MAVLink
    router, which encodes the appropriate ``SET_POSITION_TARGET_*`` message.
    """

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def guided_setpoint(
        self,
        *,
        kind: str,
        coordinate_frame: int,
        type_mask: int,
        x: float = 0.0,
        y: float = 0.0,
        z: float = 0.0,
        vx: float = 0.0,
        vy: float = 0.0,
        vz: float = 0.0,
        afx: float = 0.0,
        afy: float = 0.0,
        afz: float = 0.0,
        yaw: float = 0.0,
        yaw_rate: float = 0.0,
    ) -> dict:
        """Command a guided-mode position/velocity/acceleration setpoint.

        ``kind`` selects the frame family: ``"global_int"`` (lat/lon in 1e7,
        alt in m) or ``"local_ned"`` (metres). ``coordinate_frame`` is a
        ``MAV_FRAME_*`` integer and ``type_mask`` is the ignore-axis bitmask
        (a set bit ignores that axis). Unset axes default to zero. Requires the
        ``flight.guided_setpoint`` capability.

        Returns ``{"ok": bool, ...}`` (or a ``not_available`` shape when the
        MAVLink router is unreachable).
        """
        return await self._ipc.flight_guided_setpoint_send(
            {
                "kind": kind,
                "coordinate_frame": int(coordinate_frame),
                "type_mask": int(type_mask),
                "x": float(x),
                "y": float(y),
                "z": float(z),
                "vx": float(vx),
                "vy": float(vy),
                "vz": float(vz),
                "afx": float(afx),
                "afy": float(afy),
                "afz": float(afz),
                "yaw": float(yaw),
                "yaw_rate": float(yaw_rate),
            }
        )

    async def lease_acquire(self, *, kind: str = "motion", skill_id: str) -> dict:
        """Take the ADOS pilot's single motion lease for ``skill_id``.

        Returns ``{"ok": True, "lease_id": n}`` or ``{"ok": False, "err": ...}``
        (``busy``, ``disarmed``, ``not_guided_capable``, ``vehicle_class``,
        ``failsafe``, ``pilot_unavailable``). ``failsafe``: the flight controller
        flies a failsafe return or landing it entered by itself (an RC switch,
        or a radio, battery or EKF failsafe); a skill never takes the vehicle
        out of it, and the refusal lasts until the operator changes mode. While
        held, the pilot flies this skill's goals through its limits and obstacle
        planner; it revokes the lease on pause, land, return-home, a stick
        takeover or an FC mode change, delivered as the ``flight.lease.revoked``
        event. Requires ``flight.motion``.
        """
        return await self._ipc.flight_lease_acquire(kind=kind, skill_id=skill_id)

    async def lease_release(self, lease_id: int | str) -> dict:
        """Give the motion lease back. Requires ``flight.motion``."""
        return await self._ipc.flight_lease_release(lease_id)

    async def goal_send(self, lease_id: int | str, goal: dict) -> dict:
        """Send one goal (``kind`` follow/orbit/position/vantage, ``n, e, d``,
        velocities, ``vel_mode``, ``max_speed_mps``, optional ``yaw``,
        ``subject_ne`` with its line-of-sight 1-sigma ``subject_sigma_m``
        (the pilot keeps the vehicle clear of the subject), ``candidates``,
        ``margin_m`` and, for ``vantage``, ``vantage``: the predicted subject
        point, its covariance and the search bound). A vantage goal reports
        progress as ``flight.goal.status`` events to the holder. A lease with
        no goal for one second is revoked. Requires ``flight.motion``."""
        return await self._ipc.flight_goal_send(lease_id, goal)

    async def sticks_subscribe(self) -> dict:
        """Receive the operator's shaped sticks as ``flight.sticks`` events
        (``{lease_id, axes: [roll, pitch, thr, yaw]}``, 20 Hz) while holding the
        lease. Requires ``flight.motion``."""
        return await self._ipc.flight_sticks_subscribe()

    async def rate_setpoint(
        self,
        *,
        type_mask: int,
        qw: float = 1.0,
        qx: float = 0.0,
        qy: float = 0.0,
        qz: float = 0.0,
        body_roll_rate: float = 0.0,
        body_pitch_rate: float = 0.0,
        body_yaw_rate: float = 0.0,
        thrust: float | None = None,
    ) -> dict:
        """Command a ``SET_ATTITUDE_TARGET`` setpoint (attitude quaternion and/or
        body rates, plus collective thrust) for a GUIDED-mode vehicle.

        ``type_mask`` is the ignore-axis bitmask (a set bit ignores that axis:
        bit0 body-roll-rate, bit1 body-pitch-rate, bit2 body-yaw-rate, bit6
        throttle, bit7 attitude). The quaternion is ``(qw, qx, qy, qz)`` in
        MAVLink order (identity ``(1, 0, 0, 0)``); body rates are rad/s.
        ``thrust`` is collective thrust, normalized ``0..1`` (``-1..1`` on
        reverse-thrust vehicles), sent to the flight controller unchanged. It is
        required unless ``type_mask`` ignores throttle; leaving it out omits it
        from the request. ArduCopter reads it as thrust only with
        ``GUID_OPTIONS`` bit 3 set (the agent sets it before a supervised launch
        and the setup wizard writes it); while the bit is clear, or not yet
        read, the host sends nothing and answers ``{"sent": False, "reason":
        "thrust_is_climb_rate"}`` (or ``"thrust_semantics_unknown"``). Requires
        the ``flight.rate_setpoint`` capability, and the vehicle must be in a
        mode that accepts offboard attitude (e.g. GUIDED).

        Returns ``{"sent": bool, ...}`` (or a ``not_available`` shape when the
        MAVLink router is unreachable).
        """
        setpoint = {
            "type_mask": int(type_mask),
            "qw": float(qw),
            "qx": float(qx),
            "qy": float(qy),
            "qz": float(qz),
            "body_roll_rate": float(body_roll_rate),
            "body_pitch_rate": float(body_pitch_rate),
            "body_yaw_rate": float(body_yaw_rate),
        }
        if thrust is not None:
            setpoint["thrust"] = float(thrust)
        return await self._ipc.flight_rate_setpoint_send(setpoint)


class TelemetryClient:
    """``ctx.telemetry`` facade: extend the heartbeat with a plugin channel."""

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def extend(self, channel: str, payload: dict) -> dict:
        return await self._ipc.telemetry_extend(channel, payload)


class ConfigClient:
    """``ctx.config`` facade: live config kv with per-drone or global scope.

    Read order: drone scope (when bound) -> global -> default. The
    manifest-supplied static dict is ``ctx.static_config``; :meth:`static`
    reads it too.
    """

    def __init__(self, ipc: PluginIpcClient, static_config: dict) -> None:
        self._ipc = ipc
        self._static = dict(static_config or {})

    def static(self, key: str, default: Any = None) -> Any:
        """Read the manifest-supplied config dict; synchronous."""
        return self._static.get(key, default)

    async def get(self, key: str, default: Any = None) -> Any:
        return await self._ipc.config_get(key, default=default)

    async def set(self, key: str, value: Any, scope: str = "drone") -> dict:
        return await self._ipc.config_set(key, value, scope=scope)


class ProcessClient:
    """``ctx.process`` facade: authorize a sandboxed vendor-binary spawn."""

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def spawn(
        self,
        basename: str,
        args: list[str] | None = None,
        env: dict[str, str] | None = None,
    ) -> dict:
        return await self._ipc.process_spawn(basename, args=args, env=env)


class LifecycleClient:
    """Subscribe to GCS-side mount events.

    ``on_pause`` fires when the operator switches away from the drone
    whose detail panel hosts this plugin's UI. ``on_resume`` fires
    when the operator switches back. Plugins persist transient state
    via ``ctx.config.set`` during pause.
    """

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def on_pause(
        self, handler: Callable[[dict], Awaitable[None] | None]
    ) -> None:
        await self._ipc.event_subscribe(
            f"plugin.{self._ipc._plugin_id}.lifecycle.pause", handler
        )

    async def on_resume(
        self, handler: Callable[[dict], Awaitable[None] | None]
    ) -> None:
        await self._ipc.event_subscribe(
            f"plugin.{self._ipc._plugin_id}.lifecycle.resume", handler
        )


# ---------------------------------------------------------------------
# PluginContext
# ---------------------------------------------------------------------


class ToolsClient:
    """``ctx.tools`` facade: register MCP tool handlers.

    A plugin declares its tools in the manifest (``agent.contributes.tools``)
    and registers a handler for each here. The host routes a ``tool.invoke``
    for a declared tool name to the registered handler and returns its result
    to the MCP client. Requires the ``mcp.expose`` capability, which the host
    and the runner both gate on, so registering a handler without the grant
    still cannot be invoked.
    """

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    def register(self, name: str, handler: Callable[[dict], Any]) -> None:
        """Register ``handler`` as the callable for the declared tool ``name``.
        The handler takes the tool's argument dict and returns a JSON-able
        result (a dict is returned verbatim; anything else is wrapped in
        ``{"result": ...}``). It may be sync or async."""
        self._ipc.register_tool(name, handler)

    def tool(self, name: str | None = None) -> Callable[[Callable], Callable]:
        """Decorator form. ``@ctx.tools.tool("start_follow")`` registers the
        wrapped function as the handler for that tool (the tool name defaults
        to the function name). Returns the function unchanged so it stays
        callable in-process."""

        def _decorate(func: Callable[[dict], Any]) -> Callable[[dict], Any]:
            self._ipc.register_tool(name or func.__name__, func)
            return func

        return _decorate


class PluginContext:
    """The object handed to every lifecycle hook on the plugin class.

    Every host-facing surface is a capability-gated facade on this class.
    Plugins program against the typed interface; the IPC client is an
    implementation detail. ``config`` is the live kv (:class:`ConfigClient`)
    and ``static_config`` the manifest-supplied dict, the same split as the
    Rust SDK's ``ctx.config``.
    """

    def __init__(
        self,
        *,
        plugin_id: str,
        plugin_version: str,
        static_config: dict,
        ipc: PluginIpcClient,
        agent_id: str = "",
        data_dir: Path | None = None,
        config_dir: Path | None = None,
        temp_dir: Path | None = None,
    ) -> None:
        self.plugin_id = plugin_id
        self.plugin_version = plugin_version
        self.static_config: dict = dict(static_config or {})
        self.agent_id = agent_id
        self.data_dir = data_dir
        self.config_dir = config_dir
        self.temp_dir = temp_dir
        self.log = get_logger(f"plugin.{plugin_id}")
        self.events = EventsClient(ipc)
        self.mavlink = MavlinkClient(ipc)
        self.msp = MspClient(ipc)
        # Video-source facade: a camera / pod driver declares the pipeline's
        # stream sources (the host forwards to the supervisor, which persists the
        # list + restarts the pipeline). The host gates the video-source cap.
        self.video = VideoClient(ipc)
        # Flight facade: a flight-behavior plugin commands guided-mode setpoints
        # through a scoped sender (the host gates the flight-command cap and
        # forwards to the MAVLink router) rather than raw MAVLink writes.
        self.flight = FlightClient(ipc)
        # Front-panel buttons: the on-device input surface, for a plugin whose
        # operator has no screen. Read-only push stream.
        self.buttons = ButtonClient(ipc)
        # Vision engine facade: frame subscription (shared-memory ring),
        # model registration, inference, detection publishing, and
        # visual-odometry pose injection. The host gates the vision caps.
        # Imported lazily so the plugins package does not pull the full SDK
        # graph (which re-imports this module via the test harness) at load.
        from ados.sdk.vision import VisionClient

        self.vision = VisionClient(ipc)
        self.telemetry = TelemetryClient(ipc)
        self.config = ConfigClient(ipc, self.static_config)
        self.process = ProcessClient(ipc)
        self.lifecycle = LifecycleClient(ipc)
        # MCP tool facade: register a handler for each tool the plugin declares
        # in its manifest, so an AI client can invoke it via the MCP surface.
        self.tools = ToolsClient(ipc)
        self._ipc = ipc

    async def ping_supervisor(self) -> dict:
        return await self._ipc.ping()


__all__ = [
    "ButtonClient",
    "ConfigClient",
    "EventsClient",
    "FlightClient",
    "LifecycleClient",
    "MavlinkClient",
    "MspClient",
    "PluginContext",
    "ProcessClient",
    "TelemetryClient",
    "ToolsClient",
    "VideoClient",
    "VisionClient",
    "_matches",
]
