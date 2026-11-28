"""In-process IPC stub backing :class:`PluginTestHarness`.

The fake client matches the public surface :class:`PluginContext`
consumes (``event_publish``, ``event_subscribe``, ``ping``, ``close``)
without spinning up a UDS or a supervisor. Capability checks fire the
same :class:`CapabilityDenied` exception the real client raises so
plugin code under test sees the production failure mode.
"""

from __future__ import annotations

import asyncio
import fnmatch
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any

from ados.plugins.errors import CapabilityDenied

EventCallback = Callable[[dict], Awaitable[None] | None]


@dataclass
class _FakeEnvelope:
    """The shape :meth:`FakeIpcClient._send_request` returns: a response
    envelope with an ``args`` mapping, mirroring the real client's envelope."""

    args: dict[str, Any] = field(default_factory=dict)


class FakeIpcClient:
    """Duck-typed stand-in for :class:`PluginIpcClient`.

    Methods mirror the subset :class:`PluginContext` reaches into. The
    harness owns one instance; plugin code consumes it indirectly via
    the context's ``events``, ``vision``, and ``ping_supervisor``
    accessors.

    ``_send_request`` is the generic RPC entry the ``VisionClient`` uses,
    matching the real client's private sender. It enforces capabilities
    the same way, records every request as ``(method, args)``, and returns
    a canned response (seed one with :meth:`set_response`).
    """

    def __init__(
        self,
        *,
        plugin_id: str,
        granted_capabilities: set[str],
        live_config: dict[str, Any] | None = None,
    ) -> None:
        self.plugin_id = plugin_id
        self._granted = set(granted_capabilities)
        self._subs: dict[str, list[EventCallback]] = {}
        self.published: list[tuple[str, dict[str, Any]]] = []
        # The live kv behind ``ctx.config.get`` / ``set`` (ungated, as on the
        # host). One store: the drone/global scope split is the host's.
        self.config_store: dict[str, Any] = dict(live_config or {})
        # Vision (and any other generic-RPC) bookkeeping.
        self.requests: list[tuple[str, dict[str, Any]]] = []
        self._responses: dict[str, dict[str, Any]] = {}
        self.registered_components: list[tuple[int, str]] = []
        self.sent_mavlink: list[tuple[bytes, int | None]] = []
        self.sent_setpoints: list[dict[str, Any]] = []
        # Detection-deliver callbacks registered via the vision facade. A test
        # injects a batch with :meth:`deliver_detection`.
        self._detection_callbacks: list[
            Callable[[dict[str, Any]], Any]
        ] = []

    def grant(self, capability: str) -> None:
        self._granted.add(capability)

    def revoke(self, capability: str) -> None:
        self._granted.discard(capability)

    @property
    def granted_capabilities(self) -> frozenset[str]:
        return frozenset(self._granted)

    async def event_publish(self, topic: str, payload: dict[str, Any]) -> int:
        if "event.publish" not in self._granted:
            raise CapabilityDenied(self.plugin_id, "event.publish")
        self.published.append((topic, dict(payload)))
        return await self._deliver(topic, payload)

    async def event_subscribe(
        self, topic_pattern: str, callback: EventCallback
    ) -> None:
        if "event.subscribe" not in self._granted:
            raise CapabilityDenied(self.plugin_id, "event.subscribe")
        self._subs.setdefault(topic_pattern, []).append(callback)

    async def ping(self) -> dict[str, Any]:
        return {"pong": True, "plugin_id": self.plugin_id}

    async def close(self) -> None:
        return None

    async def config_get(self, key: str, default: Any = None) -> Any:
        return self.config_store.get(key, default)

    async def config_set(
        self, key: str, value: Any, scope: str = "drone"
    ) -> dict[str, Any]:
        self.config_store[key] = value
        return {"ok": True, "scope": scope}

    async def deliver(self, topic: str, payload: dict[str, Any]) -> int:
        """Inject an event from the harness as if a peer had published it.

        Bypasses the publish capability check; the harness models
        external sources whose capability the plugin under test does
        not own.
        """
        return await self._deliver(topic, payload)

    async def _deliver(self, topic: str, payload: dict[str, Any]) -> int:
        delivered = 0
        for pattern, callbacks in list(self._subs.items()):
            if pattern == topic or fnmatch.fnmatchcase(topic, pattern):
                for cb in callbacks:
                    result = cb(payload if isinstance(payload, dict) else {})
                    if asyncio.iscoroutine(result):
                        await result
                    delivered += 1
        return delivered

    # ------------------------------------------------------------------
    # Generic RPC + MAVLink surface (used by the vision client).
    # ------------------------------------------------------------------

    def set_response(self, method: str, args: dict[str, Any]) -> None:
        """Seed the response a future ``_send_request`` for ``method``
        returns. Lets a test stage an ``infer`` result, for example."""
        self._responses[method] = dict(args)

    async def _send_request(
        self, method: str, *, capability: str, args: dict[str, Any]
    ) -> _FakeEnvelope:
        if capability and capability not in self._granted:
            raise CapabilityDenied(self.plugin_id, capability)
        self.requests.append((method, dict(args)))
        return _FakeEnvelope(args=dict(self._responses.get(method, {})))

    async def mavlink_send(
        self, msg_bytes: bytes, component_id: int | None = None
    ) -> dict[str, Any]:
        if "mavlink.write" not in self._granted:
            raise CapabilityDenied(self.plugin_id, "mavlink.write")
        self.sent_mavlink.append((bytes(msg_bytes), component_id))
        return {"sent": True}

    async def mavlink_register_component(
        self, comp_id: int, kind: str
    ) -> dict[str, Any]:
        cap = f"mavlink.component.{kind}"
        if cap not in self._granted:
            raise CapabilityDenied(self.plugin_id, cap)
        self.registered_components.append((int(comp_id), kind))
        return {"registered": True}

    async def video_source_set(self, cameras: list[dict]) -> dict[str, Any]:
        if "video.source.set" not in self._granted:
            raise CapabilityDenied(self.plugin_id, "video.source.set")
        legs = [dict(c) for c in cameras]
        self.requests.append(("video.source.set", {"cameras": legs}))
        return self._responses.get(
            "video.source.set", {"ok": True, "count": len(legs)}
        )

    async def flight_guided_setpoint_send(
        self, setpoint: dict[str, Any]
    ) -> dict[str, Any]:
        if "flight.guided_setpoint" not in self._granted:
            raise CapabilityDenied(self.plugin_id, "flight.guided_setpoint")
        sp = dict(setpoint)
        self.sent_setpoints.append(sp)
        self.requests.append(("flight.guided_setpoint.send", sp))
        return self._responses.get(
            "flight.guided_setpoint.send", {"ok": True}
        )

    def _flight_motion(self, method: str, args: dict[str, Any]) -> dict[str, Any]:
        if "flight.motion" not in self._granted:
            raise CapabilityDenied(self.plugin_id, "flight.motion")
        self.requests.append((method, args))
        return self._responses.get(method, {"ok": True})

    async def flight_lease_acquire(self, *, kind: str, skill_id: str) -> dict[str, Any]:
        reply = self._flight_motion("flight.lease.acquire", {"kind": kind, "skill_id": skill_id})
        return reply if "flight.lease.acquire" in self._responses else {"ok": True, "lease_id": 1}

    async def flight_lease_release(self, lease_id: int | str) -> dict[str, Any]:
        return self._flight_motion("flight.lease.release", {"lease_id": lease_id})

    async def flight_goal_send(self, lease_id: int | str, goal: dict[str, Any]) -> dict[str, Any]:
        return self._flight_motion("flight.goal.send", {"lease_id": lease_id, "goal": dict(goal)})

    async def flight_sticks_subscribe(self) -> dict[str, Any]:
        return self._flight_motion("flight.sticks.subscribe", {})

    async def vision_subscribe_detections(
        self, callback: Callable[[dict[str, Any]], Any]
    ) -> None:
        """Record a detection-deliver callback. The subscribe RPC itself is sent
        by the vision facade via ``_send_request``; this only registers the
        local deliver handler, matching the real client."""
        self._detection_callbacks.append(callback)

    async def deliver_detection(self, payload: dict[str, Any]) -> int:
        """Inject a ``vision.deliver_detection`` payload (``{batch,
        timestamp_ms}``) as if the host pushed it, invoking every registered
        detection callback. Returns the number invoked."""
        delivered = 0
        for cb in list(self._detection_callbacks):
            result = cb(payload)
            if asyncio.iscoroutine(result):
                await result
            delivered += 1
        return delivered
