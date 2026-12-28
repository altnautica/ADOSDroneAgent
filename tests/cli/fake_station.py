"""A ground station's HTTP surface for the CLI tests: canned answers by route,
and a record of what was asked."""

from __future__ import annotations

import copy
from typing import Any

import pytest

from ados.cli import _agent_http

FLEET = "/api/v1/ground-station/fleet"
NETWORK = "/api/v1/ground-station/network"
NOT_A_STATION = (404, {"detail": {"error": {"code": "E_PROFILE_MISMATCH"}}})


def member(slot: int, name: str, **changes: Any) -> dict[str, Any]:
    return {
        "slot": slot,
        "device_id": f"drone-{slot:04d}",
        "name": name,
        "bearer": "wifi",
        "ap_id": "a",
        "via_router": False,
        "group": None,
        "signal_dbm": -58,
        "rx_mbps": 120.0,
        "tier": "grid",
        "tier_pinned": False,
        "focus": False,
        "armed": False,
        "system_id_conflict": False,
        "video": {"grid_kbps": 800.0, "main_kbps": None, "last_frame_age_ms": 40},
        **changes,
    }


def hotspot(radio_id: str, channel: int, **changes: Any) -> dict[str, Any]:
    return {
        "id": radio_id,
        "channel": channel,
        "up": True,
        "error": None,
        "stations": 1,
        "max_stations": 13,
        "busy_pct": 31.0,
        **changes,
    }


def router_view(**changes: Any) -> dict[str, Any]:
    """What the station answers about its fleet router."""
    return {
        "addr": "192.168.50.10",
        "enabled": True,
        "iface": "eno1",
        "interface": "",
        "passphrase_set": True,
        "ports": [{"addr": "192.168.50.10", "mac": "02:00:00:00:00:0a", "name": "eno1"}],
        "problem": None,
        "ssid": "Field",
        "warnings": [],
        **changes,
    }


def document(*members: dict[str, Any], hotspots: list[dict[str, Any]] | None = None) -> dict:
    return {
        "v": 1,
        "summary": {"drones": len(members), "focus_used": 0, "focus_max": 4},
        "hotspots": [hotspot("a", 36)] if hotspots is None else hotspots,
        "router": None,
        "radio_groups": [],
        "reserved": [],
        "members": list(members),
    }


class FakeStation:
    """Answers ``(method, path)`` with a body, a ``(status, body)`` or, for a
    list, each entry in turn (the last one repeats). An exception is raised."""

    def __init__(self) -> None:
        self.routes: dict[tuple[str, str], Any] = {}
        self.calls: list[tuple[str, str, Any]] = []

    def on(self, method: str, path: str, answer: Any) -> None:
        self.routes[(method, path)] = answer

    def sent(self, method: str, path: str) -> list[Any]:
        """The body, or the query, of each request to a route."""
        return [body for m, p, body in self.calls if (m, p) == (method, path)]

    def request(
        self,
        method: str,
        path: str,
        *,
        json_body: Any = None,
        params: dict[str, str] | None = None,
        timeout: float | None = None,
        check: bool = True,
    ) -> tuple[int, dict[str, Any]]:
        self.calls.append((method, path, json_body if json_body is not None else params))
        answer = self.routes.get((method, path), (404, {"detail": "Not Found"}))
        if isinstance(answer, list):
            answer = answer.pop(0) if len(answer) > 1 else answer[0]
        if isinstance(answer, BaseException):
            raise answer
        status, body = answer if isinstance(answer, tuple) else (200, answer)
        return status, copy.deepcopy(body)


def install(monkeypatch: pytest.MonkeyPatch) -> FakeStation:
    fake = FakeStation()
    monkeypatch.setattr(_agent_http, "request", fake.request)
    return fake
