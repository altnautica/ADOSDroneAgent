"""Tests for POST /api/v1/setup/apply (batch settings apply)."""

from __future__ import annotations

import pytest
from fastapi.testclient import TestClient

from ados.api.server import create_app
from tests.api_runtime_utils import build_api_runtime


@pytest.fixture
def agent_app():
    return build_api_runtime()


@pytest.fixture
def client(agent_app):
    fastapi_app = create_app(agent_app)
    return TestClient(fastapi_app)


def test_apply_empty_body_returns_ok_with_no_sections(client) -> None:
    resp = client.post("/api/v1/setup/apply", json={})
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert data["sections"] == {}
    assert data["rolled_back"] == []
    assert data["rollback_failed"] == {}


def test_apply_profile_only_applies_and_returns_ok(client, agent_app) -> None:
    resp = client.post(
        "/api/v1/setup/apply",
        json={"profile": {"profile": "ground_station", "ground_role": "relay"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert "profile" in data["sections"]
    assert data["sections"]["profile"]["ok"] is True
    assert agent_app.config.agent.profile == "ground_station"
    assert agent_app.config.ground_station.role == "relay"


def test_apply_profile_and_ui_both_apply(client, agent_app) -> None:
    resp = client.post(
        "/api/v1/setup/apply",
        json={
            "profile": {"profile": "drone"},
            "ui": {"theme": "light"},
        },
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert data["sections"]["profile"]["ok"] is True
    assert data["sections"]["ui"]["ok"] is True
    assert agent_app.config.agent.profile == "drone"
    assert agent_app.config.ui.theme == "light"


def test_apply_regulatory_pins_region(client, agent_app) -> None:
    resp = client.post(
        "/api/v1/setup/apply",
        json={"regulatory": {"mode": "region", "region": "de"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert data["sections"]["regulatory"]["ok"] is True
    assert data["sections"]["regulatory"]["data"]["restart_required"] is True
    assert agent_app.config.network.regulatory.mode == "region"
    # Region code is uppercased on apply.
    assert agent_app.config.network.regulatory.region == "DE"
    assert agent_app.config.network.regulatory.ack_at is not None


def test_apply_regulatory_unrestricted_clears_region(client, agent_app) -> None:
    agent_app.config.network.regulatory.mode = "region"
    agent_app.config.network.regulatory.region = "DE"
    resp = client.post(
        "/api/v1/setup/apply",
        json={"regulatory": {"mode": "unrestricted"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert data["sections"]["regulatory"]["ok"] is True
    assert agent_app.config.network.regulatory.mode == "unrestricted"
    assert agent_app.config.network.regulatory.region is None


def test_apply_regulatory_bad_region_rejected(client, agent_app) -> None:
    resp = client.post(
        "/api/v1/setup/apply",
        json={"regulatory": {"mode": "region", "region": "USA"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["regulatory"]["ok"] is False
    # Posture stays at the default; nothing was persisted.
    assert agent_app.config.network.regulatory.mode == "unrestricted"


def test_apply_advanced_bad_log_level_rolls_back_profile(client, agent_app) -> None:
    # Capture pre-state so we can assert rollback restored it.
    prior_profile = agent_app.config.agent.profile

    resp = client.post(
        "/api/v1/setup/apply",
        json={
            "profile": {"profile": "ground_station", "ground_role": "direct"},
            "advanced": {"log_level": "tachyon"},
        },
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["profile"]["ok"] is True
    assert data["sections"]["advanced"]["ok"] is False
    # Rollback list contains the section that succeeded then was reverted.
    assert "profile" in data["rolled_back"]
    # Live config is back to where it was before the call.
    assert agent_app.config.agent.profile == prior_profile


def test_apply_never_raises_500_on_bad_pydantic_input(client) -> None:
    # The profile field must be one of the literal values; an invalid
    # literal trips Pydantic and the route surfaces 422 (validation),
    # never an unhandled 500.
    resp = client.post(
        "/api/v1/setup/apply",
        json={"profile": {"profile": "definitely-not-a-valid-profile"}},
    )
    assert resp.status_code == 422
    body = resp.json()
    assert "detail" in body


def test_apply_unknown_top_level_field_is_ignored(client) -> None:
    # Pydantic's default behaviour is to ignore unknown fields, so a
    # caller that ships extra keys gets a clean ok response with no
    # sections processed.
    resp = client.post(
        "/api/v1/setup/apply",
        json={"banana": {"flavor": "yellow"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert data["sections"] == {}


@pytest.fixture
def wifi_daemon(monkeypatch):
    """A stand-in for the network daemon's command socket: ``serve(reply)``
    answers one request and returns the list the request lands in."""
    import json
    import socket
    import tempfile
    import threading

    with tempfile.TemporaryDirectory(dir="/tmp") as run_dir:
        monkeypatch.setenv("ADOS_RUN_DIR", run_dir)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(f"{run_dir}/wifi-cmd.sock")
        listener.listen(1)
        requests: list[dict] = []

        def serve(reply: dict) -> list[dict]:
            def _answer() -> None:
                conn, _ = listener.accept()
                with conn:
                    requests.append(json.loads(conn.makefile().readline()))
                    conn.sendall(json.dumps(reply).encode() + b"\n")

            threading.Thread(target=_answer, daemon=True).start()
            return requests

        yield serve
        listener.close()


@pytest.mark.posix
def test_apply_network_joins_wifi_through_the_daemon(client, agent_app, wifi_daemon) -> None:
    requests = wifi_daemon({"ok": True, "joined": True, "ip": "10.0.0.7", "error": None})
    resp = client.post(
        "/api/v1/setup/apply",
        json={
            "network": {
                "wifi_ssid": " field-net ",
                "wifi_password": "hunter2222",
                "hotspot_enabled": True,
            }
        },
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    assert data["sections"]["network"]["ok"] is True
    assert data["sections"]["wifi"]["data"] == {"joined": True, "ip": "10.0.0.7"}
    assert requests == [
        {"op": "wifi_join", "ssid": "field-net", "passphrase": "hunter2222", "force": False}
    ]
    assert agent_app.config.network.hotspot.enabled is True
    assert "hunter2222" not in resp.text


@pytest.mark.posix
def test_a_refused_wifi_join_fails_the_batch_and_restores_the_config(
    client, agent_app, wifi_daemon
) -> None:
    wifi_daemon({"ok": True, "joined": False, "error": "station_busy_ap_active"})
    resp = client.post(
        "/api/v1/setup/apply",
        json={
            "network": {"wifi_ssid": "field-net", "hotspot_enabled": True},
            "advanced": {"log_level": "debug"},
        },
    )
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["wifi"]["ok"] is False
    assert "access point" in data["sections"]["wifi"]["message"]
    assert data["rolled_back"] == ["advanced", "network"]
    assert agent_app.config.network.hotspot.enabled is False
    assert agent_app.config.logging.level != "debug"


@pytest.mark.posix
def test_a_wifi_join_without_the_network_daemon_is_not_reported_as_applied(
    client, monkeypatch, tmp_path
) -> None:
    monkeypatch.setenv("ADOS_RUN_DIR", str(tmp_path))
    resp = client.post("/api/v1/setup/apply", json={"network": {"wifi_ssid": "field-net"}})
    data = resp.json()
    assert data["overall"] is False
    assert "did not answer" in data["sections"]["wifi"]["message"]


def test_a_wifi_password_without_a_network_name_is_refused(client) -> None:
    resp = client.post(
        "/api/v1/setup/apply", json={"network": {"wifi_password": "hunter2222"}}
    )
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["network"]["ok"] is False
    assert "wifi" not in data["sections"]


def test_apply_advanced_log_level_persists_to_logging_config(
    client, agent_app
) -> None:
    # The log level lands on config.logging.level (the field every service
    # reads at start), not a phantom agent.log_level, and is reported changed.
    assert agent_app.config.logging.level != "debug"
    resp = client.post(
        "/api/v1/setup/apply",
        json={"advanced": {"log_level": "debug"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    section = data["sections"]["advanced"]
    assert section["ok"] is True
    assert "log_level" in section["data"]["fields"]
    assert agent_app.config.logging.level == "debug"


def test_apply_advanced_board_override_writes_file(
    client, monkeypatch, tmp_path
) -> None:
    # A valid slug is written to the board_override file the HAL detector
    # reads (honoring the ADOS_ETC_DIR sandbox override), not silently
    # acknowledged. Clearing it removes the file.
    monkeypatch.setenv("ADOS_ETC_DIR", str(tmp_path))
    from ados.setup.advanced import board_override_path, read_board_override

    resp = client.post(
        "/api/v1/setup/apply",
        json={"advanced": {"board_override": "rpi4b"}},
    )
    assert resp.status_code == 200
    assert resp.json()["sections"]["advanced"]["ok"] is True
    assert board_override_path().exists()
    assert read_board_override() == "rpi4b"

    # Clearing writes nothing back and removes the file.
    resp = client.post(
        "/api/v1/setup/apply",
        json={"advanced": {"board_override": ""}},
    )
    assert resp.status_code == 200
    assert resp.json()["sections"]["advanced"]["ok"] is True
    assert not board_override_path().exists()
    assert read_board_override() == ""


def test_apply_advanced_rejects_bad_board_override(client) -> None:
    resp = client.post(
        "/api/v1/setup/apply",
        json={"advanced": {"board_override": "../etc/passwd"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["advanced"]["ok"] is False


def test_apply_advanced_rejects_a_board_override_that_names_no_profile(client) -> None:
    # A well-formed slug that is not a board-profile stem is refused rather than
    # written: the override is the escape hatch for a mis-detected board, so a
    # token that changes nothing must not be reported as applied.
    resp = client.post(
        "/api/v1/setup/apply",
        json={"advanced": {"board_override": "rock5c"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["sections"]["advanced"]["ok"] is False
    # The message names the legal values (the YAML filename stems).
    assert "rock-5c-lite" in data["sections"]["advanced"]["message"]


def test_apply_ui_theme_writes_to_live_config(client, agent_app) -> None:
    # Default config theme is "dark"; flipping to "light" via /apply must
    # land on the live config and report through the section response.
    assert agent_app.config.ui.theme == "dark"
    resp = client.post(
        "/api/v1/setup/apply",
        json={"ui": {"theme": "light"}},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is True
    section = data["sections"]["ui"]
    assert section["ok"] is True
    assert section["data"]["changed"] is True
    assert section["data"]["theme"] == "light"
    assert agent_app.config.ui.theme == "light"


def test_apply_ui_theme_rejects_unknown_value(client, agent_app) -> None:
    # Unknown literal trips Pydantic validation at the request boundary
    # and surfaces 422, not a 500.
    resp = client.post(
        "/api/v1/setup/apply",
        json={"ui": {"theme": "not-a-real-theme"}},
    )
    assert resp.status_code == 422
    body = resp.json()
    assert "detail" in body
    # Live config is untouched.
    assert agent_app.config.ui.theme == "dark"


def test_apply_ui_then_failing_advanced_rolls_back_theme(
    client, agent_app
) -> None:
    # Capture the prior theme so we can prove rollback restored it.
    prior_theme = agent_app.config.ui.theme
    assert prior_theme == "dark"
    resp = client.post(
        "/api/v1/setup/apply",
        json={
            "ui": {"theme": "light"},
            "advanced": {"log_level": "tachyon"},
        },
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["overall"] is False
    assert data["sections"]["ui"]["ok"] is True
    assert data["sections"]["advanced"]["ok"] is False
    # The succeeded ui section must be reverted in reverse order.
    assert "ui" in data["rolled_back"]
    assert agent_app.config.ui.theme == prior_theme


class _FailingSaveRuntime:
    """Minimal runtime whose write_config reports the given persist outcome.

    Lets the setter unit tests exercise the loud-fail path: a write that
    fails (or raises) must surface ok=False, never a phantom success.
    """

    def __init__(self, config, *, save_result=True, raise_on_save=False) -> None:
        self.config = config
        self._save_result = save_result
        self._raise_on_save = raise_on_save

    def write_config(self, values):
        from ados.core.config.writer import ConfigWriteResult

        if self._raise_on_save:
            raise OSError("disk full")
        if self._save_result:
            return ConfigWriteResult(ok=True, changed=tuple(values))
        return ConfigWriteResult(ok=False, error="config lock unavailable")


def _facade(**kwargs):
    from ados.api.runtime import ApiRuntimeFacade
    from ados.core.config import ADOSConfig

    return ApiRuntimeFacade(_FailingSaveRuntime(ADOSConfig(), **kwargs))


def test_apply_network_surfaces_a_failed_persist() -> None:
    from ados.setup.models import NetworkApplyRequest
    from ados.setup.network import apply_network

    req = NetworkApplyRequest(hotspot_enabled=True)

    # A failed write must surface ok=False with its reason, not a phantom success.
    result = apply_network(_facade(save_result=False), req)
    assert result.ok is False
    assert "not saved" in result.message.lower()
    assert "lock" in result.message

    # A write that raises must also surface ok=False.
    result = apply_network(_facade(raise_on_save=True), NetworkApplyRequest(hotspot_enabled=True))
    assert result.ok is False

    # A successful write reports ok=True and the persisted change.
    result = apply_network(_facade(save_result=True), NetworkApplyRequest(hotspot_enabled=True))
    assert result.ok is True
    assert "hotspot_enabled" in result.data["fields"]


def test_apply_advanced_surfaces_a_failed_log_level_persist() -> None:
    from ados.setup.advanced import apply_advanced
    from ados.setup.models import AdvancedApplyRequest

    result = apply_advanced(_facade(save_result=False), AdvancedApplyRequest(log_level="debug"))
    assert result.ok is False
    assert "not saved" in result.message.lower()


def test_setters_report_a_failed_write_instead_of_success() -> None:
    from ados.setup.models import UiApplyRequest, WfbApplyRequest
    from ados.setup.profile import apply_profile
    from ados.setup.sections import apply_ui, apply_wfb

    failing = _facade(save_result=False)
    for result in (
        apply_profile(failing, profile="ground_station", ground_role="relay"),
        apply_ui(failing, UiApplyRequest(theme="light")),
        apply_wfb(failing, WfbApplyRequest(mcs_index=3)),
    ):
        assert result.ok is False
        assert "not saved" in result.message


def _record_dispatch(monkeypatch) -> list[str]:
    """Replace both restart paths with recorders; returns the call log."""
    import ados.setup.profile as profile_mod

    calls: list[str] = []

    def switch() -> tuple[bool, str]:
        calls.append("switch")
        return True, "queued"

    def restart() -> tuple[bool, str]:
        calls.append("restart")
        return True, "queued"

    monkeypatch.setattr(profile_mod, "dispatch_profile_switch", switch)
    monkeypatch.setattr(profile_mod, "_restart_agent", restart)
    return calls


def test_a_profile_change_runs_the_unit_switch_not_a_restart(
    client, agent_app, monkeypatch
) -> None:
    # Regression: a runtime profile change only restarted the supervisor, so
    # the previous profile's units stayed enabled and any still running were
    # carried into the new profile.
    calls = _record_dispatch(monkeypatch)
    agent_app.config.agent.profile = "ground_station"
    agent_app.config.mavlink.injector_arbitration = True
    resp = client.post(
        "/api/v1/setup/apply",
        json={"profile": {"profile": "drone", "auto_restart": True}},
    )
    assert resp.status_code == 200
    section = resp.json()["sections"]["profile"]
    assert section["data"]["profile_switch"] is True
    assert section["data"]["auto_restart_ok"] is True
    assert calls == ["switch"]
    assert agent_app.config.agent.profile == "drone"
    # The ground station's arbitration goes with it, as an install does.
    assert agent_app.config.mavlink.injector_arbitration is False
    assert section["message"] == "Profile set to drone. Restarting agent."


def test_a_profile_change_without_restart_names_the_switch(
    client, agent_app, monkeypatch
) -> None:
    # A plain restart leaves the old profile's services enabled, so the
    # advice is the switch itself, not "restart the agent".
    calls = _record_dispatch(monkeypatch)
    agent_app.config.agent.profile = "ground_station"
    resp = client.post(
        "/api/v1/setup/apply",
        json={"profile": {"profile": "drone", "auto_restart": False}},
    )
    assert resp.status_code == 200
    section = resp.json()["sections"]["profile"]
    assert section["data"]["profile_switch"] is True
    assert calls == []
    assert "Restart the agent" not in section["message"]
    assert "Apply again with restart on" in section["message"]
    assert "sudo /opt/ados/bin/ados-supervisor switch-profile" in section["message"]


def test_the_profile_route_dispatches_the_switch_itself(
    client, agent_app, monkeypatch
) -> None:
    calls = _record_dispatch(monkeypatch)
    agent_app.config.agent.profile = "ground_station"
    resp = client.post(
        "/api/v1/setup/profile", json={"profile": "drone", "auto_restart": True}
    )
    assert resp.status_code == 200
    assert calls == ["switch"]
    assert resp.json()["message"] == "Profile set to drone. Restarting agent."


def test_a_switch_into_a_ground_station_turns_arbitration_on(
    client, agent_app, monkeypatch
) -> None:
    calls = _record_dispatch(monkeypatch)
    agent_app.config.agent.profile = "drone"
    resp = client.post(
        "/api/v1/setup/apply",
        json={"profile": {"profile": "ground_station", "auto_restart": True}},
    )
    assert resp.status_code == 200
    assert calls == ["switch"]
    assert agent_app.config.agent.profile == "ground_station"
    assert agent_app.config.mavlink.injector_arbitration is True


def test_a_role_change_alone_restarts_the_supervisor(
    client, agent_app, monkeypatch
) -> None:
    calls = _record_dispatch(monkeypatch)
    agent_app.config.agent.profile = "ground_station"
    agent_app.config.ground_station.role = "direct"
    resp = client.post(
        "/api/v1/setup/apply",
        json={
            "profile": {
                "profile": "ground_station",
                "ground_role": "relay",
                "auto_restart": True,
            }
        },
    )
    assert resp.status_code == 200
    assert "profile_switch" not in resp.json()["sections"]["profile"]["data"]
    assert calls == ["restart"]


@pytest.mark.posix
def test_the_switch_runs_the_supervisor_one_shot_as_a_transient_unit(
    monkeypatch,
) -> None:
    import subprocess

    from ados.setup.profile import dispatch_profile_switch

    seen: list[list[str]] = []

    def fake_run(cmd, **_kwargs):
        seen.append(cmd)
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(subprocess, "run", fake_run)
    assert dispatch_profile_switch() == (True, "profile switch dispatched via systemd-run")
    assert seen == [
        [
            "systemd-run",
            "--unit=ados-profile-switch",
            "--collect",
            "--no-block",
            "--quiet",
            "/opt/ados/bin/ados-supervisor",
            "switch-profile",
        ]
    ]


def test_a_rollback_keeps_an_explicit_arbitration_false(tmp_path) -> None:
    # A false the operator wrote is restored as written; only a key the file
    # never set is restored by removing it again.
    from types import SimpleNamespace

    from ados.api.routes.setup.apply import _capture_section_snapshot
    from ados.api.runtime import ApiRuntimeFacade, StandaloneApiRuntime
    from ados.core.config import ADOSConfig
    from ados.core.config.writer import REMOVE

    leaf = "mavlink.injector_arbitration"
    explicit = tmp_path / "explicit.yaml"
    explicit.write_text("mavlink:\n  injector_arbitration: false\n", encoding="utf-8")
    absent = tmp_path / "absent.yaml"
    absent.write_text("agent:\n  profile: drone\n", encoding="utf-8")

    def has_leaf(path):
        return lambda dotted: StandaloneApiRuntime.config_has_leaf(
            SimpleNamespace(_config_path=path), dotted
        )

    def snapshot(**runtime) -> object:
        facade = ApiRuntimeFacade(SimpleNamespace(config=ADOSConfig(), **runtime))
        return _capture_section_snapshot(facade, "profile")[leaf]

    assert snapshot(config_has_leaf=has_leaf(explicit)) is False
    assert snapshot(config_has_leaf=has_leaf(absent)) is REMOVE
    # A runtime that cannot tell restores the value it read.
    assert snapshot() is False
