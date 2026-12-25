"""Tests for the WFB section of POST /api/v1/setup/apply."""

from __future__ import annotations

import json

import httpx
import pytest
from fastapi.testclient import TestClient

import ados.setup.sections as sections_mod
from ados.api.server import create_app
from tests.api_runtime_utils import build_api_runtime

#: Where the radio is before a test: a hop has left the configured channel 149.
_LIVE = {"channel": 153, "tx_power_dbm": 5}

#: A later section that always fails: the display install needs an id.
_FAILING_LATER = {"display": {"display_id": ""}}


class _NativeFront:
    """A stand-in for the native control surface's WFB routes, and the radio
    behind them: an accepted request moves ``radio``."""

    def __init__(self) -> None:
        self.answers: dict[tuple[str, str], tuple[int, dict]] = {
            ("POST", "/api/wfb/channel"): (202, {"status": "initiated"}),
            ("PUT", "/api/wfb/tx-power"): (200, {"effective_dbm": 8, "persisted": True}),
        }
        self.radio = dict(_LIVE)
        self.writes: list[tuple[str, str, dict]] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        if request.method == "GET":
            assert request.url.path == "/api/wfb"
            return httpx.Response(200, json={"operating_channel": self.radio["channel"]})
        body = json.loads(request.content)
        self.writes.append((request.method, request.url.path, body))
        status, answer = self.answers[(request.method, request.url.path)]
        if status < 300:
            self.radio.update({k: v for k, v in body.items() if k in self.radio})
        return httpx.Response(status, json=answer)


@pytest.fixture
def native(monkeypatch) -> _NativeFront:
    front = _NativeFront()
    monkeypatch.setattr(sections_mod, "_control_transport", lambda: httpx.MockTransport(front))
    monkeypatch.setattr(sections_mod, "_HOP_SETTLE_S", 0.0)
    return front


@pytest.fixture
def agent_app():
    return build_api_runtime()


@pytest.fixture
def client(agent_app):
    return TestClient(create_app(agent_app))


def test_apply_wfb_uses_native_routes(client, native) -> None:
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"channel": 161, "tx_power_dbm": 8}})
    assert resp.status_code == 200
    section = resp.json()["sections"]["wfb"]
    assert section["ok"] is True
    assert native.writes == [
        ("POST", "/api/wfb/channel", {"channel": 161, "force": False}),
        ("PUT", "/api/wfb/tx-power", {"tx_power_dbm": 8, "force": False}),
    ]
    assert section["data"]["native"]["channel"]["status"] == 202
    assert section["data"]["native"]["tx_power_dbm"]["body"]["persisted"] is True
    # A live hop needs no restart.
    assert "restart_required" not in section["data"]


@pytest.mark.parametrize(
    ("query", "body"), [("", {"force": True}), ("?force=1", {}), ("?force=true", {})]
)
def test_either_form_of_the_armed_override_reaches_the_native_routes(
    client, native, query, body
) -> None:
    resp = client.post(f"/api/v1/setup/apply{query}", json={"wfb": {"channel": 161}, **body})
    assert resp.json()["overall"] is True
    assert native.writes == [("POST", "/api/wfb/channel", {"channel": 161, "force": True})]


@pytest.mark.parametrize("state", [None, {"armed": True}])
def test_the_interlock_belongs_to_the_native_front(native, state) -> None:
    """This API runs behind it, so it never judges the vehicle a second time: a
    node with no vehicle has no armed state to show."""
    client = TestClient(create_app(build_api_runtime(state=state)))
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"channel": 161}})
    assert resp.status_code == 200
    assert resp.json()["overall"] is True


def test_apply_wfb_reports_a_native_refusal(client, native) -> None:
    native.answers[("POST", "/api/wfb/channel")] = (
        400,
        {"detail": "Invalid channel 7. Valid channels: [36]"},
    )
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"channel": 7}})
    data = resp.json()
    section = data["sections"]["wfb"]
    assert section["ok"] is False
    assert "400" in section["message"]
    assert section["data"]["native"]["channel"]["status"] == 400
    # The radio took nothing, so there is nothing to undo.
    assert len(native.writes) == 1
    assert data["rolled_back"] == []
    assert data["rollback_failed"] == {}


def test_a_failed_later_section_puts_the_live_radio_back(client, agent_app, native) -> None:
    configured = agent_app.config.video.wfb.channel
    resp = client.post(
        "/api/v1/setup/apply",
        json={"wfb": {"channel": 161, "tx_power_dbm": 8}, **_FAILING_LATER},
    )
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["wfb"]["ok"] is True
    # Back on the channel it was operating on, not the configured one.
    assert native.radio == _LIVE
    assert data["rolled_back"] == ["wfb"]
    assert data["rollback_failed"] == {}
    assert agent_app.config.video.wfb.channel == configured


def test_a_power_refusal_undoes_the_hop_before_it(client, native) -> None:
    native.answers[("PUT", "/api/wfb/tx-power")] = (400, {"detail": {"error": "above_ceiling"}})
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"channel": 161, "tx_power_dbm": 30}})
    data = resp.json()
    assert data["sections"]["wfb"]["ok"] is False
    assert native.radio == _LIVE
    assert data["rolled_back"] == ["wfb"]


def test_a_radio_that_cannot_be_put_back_is_named(client, native, monkeypatch) -> None:
    real = sections_mod.apply_wfb

    def then_the_peer_goes(*args, **kwargs):
        result = real(*args, **kwargs)
        native.answers[("POST", "/api/wfb/channel")] = (
            409,
            {"detail": {"error": "hop_refused", "message": "no peer"}},
        )
        return result

    monkeypatch.setattr("ados.api.routes.setup.apply.apply_wfb", then_the_peer_goes)
    resp = client.post(
        "/api/v1/setup/apply",
        json={"ui": {"theme": "light"}, "wfb": {"channel": 161}, **_FAILING_LATER},
    )
    data = resp.json()
    assert data["rolled_back"] == ["ui"]
    assert list(data["rollback_failed"]) == ["wfb"]
    assert "no peer" in data["rollback_failed"]["wfb"]
    assert native.radio["channel"] == 161


def test_another_sections_refusal_never_moves_the_radio(client, native) -> None:
    resp = client.post(
        "/api/v1/setup/apply",
        json={"wfb": {"channel": 161}, "advanced": {"log_level": "tachyon"}},
    )
    data = resp.json()
    assert data["overall"] is False
    assert "wfb" not in data["sections"]
    assert native.writes == []


def test_apply_wfb_unchanged_channel_makes_no_call(client, agent_app, native) -> None:
    current = agent_app.config.video.wfb.channel
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"channel": current}})
    assert resp.json()["sections"]["wfb"]["ok"] is True
    assert native.writes == []


def test_apply_wfb_mcs_index_persists_and_marks_reboot(client, agent_app, native) -> None:
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"mcs_index": 4}})
    data = resp.json()
    assert data["sections"]["wfb"]["ok"] is True
    assert agent_app.config.video.wfb.mcs_index == 4
    assert data["sections"]["wfb"]["data"].get("restart_required") is True
    assert native.writes == []


def test_apply_wfb_invalid_mcs_makes_no_native_call(client, native) -> None:
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"mcs_index": 9, "channel": 161}})
    assert resp.json()["sections"]["wfb"]["ok"] is False
    assert native.writes == []


def test_apply_wfb_topology_persists(client, agent_app, native) -> None:
    resp = client.post("/api/v1/setup/apply", json={"wfb": {"topology": "powered_hub"}})
    assert resp.json()["sections"]["wfb"]["ok"] is True
    assert agent_app.config.video.wfb.topology == "powered_hub"


def test_apply_wfb_rollback_restores_the_config_leaves(client, agent_app, native) -> None:
    prior_mcs = agent_app.config.video.wfb.mcs_index
    new_mcs = 5 if prior_mcs != 5 else 6
    resp = client.post(
        "/api/v1/setup/apply", json={"wfb": {"mcs_index": new_mcs}, **_FAILING_LATER}
    )
    data = resp.json()
    assert data["sections"]["wfb"]["ok"] is True
    assert data["rolled_back"] == ["wfb"]
    assert agent_app.config.video.wfb.mcs_index == prior_mcs
    # Nothing live changed, so nothing live is put back.
    assert native.writes == []
