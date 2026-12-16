"""``ados remote tailscale`` and the remote-access line of ``ados status``."""

from __future__ import annotations

from typing import Any

import pytest
from click.testing import CliRunner

from ados.cli import _agent_http, remote
from ados.cli.remote import remote_access_summary, remote_group, status_lines

runner = CliRunner()

RUNNING = {
    "schema": 1,
    "installed": True,
    "version": "1.90.0",
    "backend_state": "Running",
    "auth_url": None,
    "dns_name": "drone-1.example-tailnet.ts.net",
    "tailnet": "example-tailnet.ts.net",
    "ips": ["100.64.0.1"],
    "https_available": True,
    "serve": {"enabled": True, "url": "https://drone-1.example-tailnet.ts.net"},
    "install_job": None,
    "updated_at_ms": 0,
}


@pytest.mark.parametrize(
    ("native", "cloudflare", "expected"),
    [
        (None, "disabled", "off"),
        ({"tailscale": {"state": "absent", "url": None}}, "disabled", "off"),
        (
            {"tailscale": {"state": "running", "url": "https://drone-1.example-tailnet.ts.net"}},
            "disabled",
            "tailscale running https://drone-1.example-tailnet.ts.net",
        ),
        (
            {"tailscale": {"state": "needs_login", "url": None}, "cloudflare": {"enabled": True}},
            "running",
            "tailscale not connected / cloudflare running",
        ),
    ],
)
def test_status_line_names_every_remote_path(native, cloudflare, expected) -> None:
    assert remote_access_summary(native, cloudflare) == expected


def test_status_lines_show_the_published_address() -> None:
    lines = "\n".join(status_lines(RUNNING))
    assert "Tailscale: running" in lines
    assert "https://drone-1.example-tailnet.ts.net" in lines
    absent = "\n".join(status_lines({"installed": False}))
    assert "ados remote tailscale install" in absent


def _fake_request(calls: list[tuple[str, str, Any]], answers: dict[str, tuple[int, dict]]):
    def fake(method: str, path: str, *, json_body: Any = None, check: bool = True, **_: Any):
        calls.append((method, path, json_body))
        return answers[path]

    return fake


def test_connect_prints_the_login_link(monkeypatch) -> None:
    calls: list[tuple[str, str, Any]] = []
    answers = {
        "/api/remote-access/tailscale/connect": (
            200,
            {"status": {}, "auth_url": "https://login.tailscale.com/a/abc123"},
        )
    }
    monkeypatch.setattr(_agent_http, "request", _fake_request(calls, answers))
    result = runner.invoke(remote_group, ["tailscale", "connect"])
    assert result.exit_code == 0, result.output
    assert "https://login.tailscale.com/a/abc123" in result.output
    assert calls == [("POST", "/api/remote-access/tailscale/connect", {})]


def test_connect_sends_the_auth_key_and_never_echoes_it(monkeypatch) -> None:
    calls: list[tuple[str, str, Any]] = []
    answers = {
        "/api/remote-access/tailscale/connect": (200, {"status": RUNNING, "auth_url": None})
    }
    monkeypatch.setattr(_agent_http, "request", _fake_request(calls, answers))
    result = runner.invoke(
        remote_group,
        ["tailscale", "connect"],
        env={"ADOS_TAILSCALE_AUTH_KEY": "tskey-auth-k3y"},
    )
    assert result.exit_code == 0, result.output
    assert calls[0][2] == {"auth_key": "tskey-auth-k3y"}
    assert "tskey-auth-k3y" not in result.output


def test_https_on_explains_a_tailnet_without_certificates(monkeypatch) -> None:
    calls: list[tuple[str, str, Any]] = []
    answers = {
        "/api/remote-access/tailscale/https": (
            412,
            {"error": "https_not_enabled_in_tailnet", "admin_url": remote.HTTPS_ADMIN_URL},
        )
    }
    monkeypatch.setattr(_agent_http, "request", _fake_request(calls, answers))
    result = runner.invoke(remote_group, ["tailscale", "https", "on"])
    assert result.exit_code != 0
    assert remote.HTTPS_ADMIN_URL in result.output
    assert calls == [("POST", "/api/remote-access/tailscale/https", {"enabled": True})]


def test_logout_asks_first(monkeypatch) -> None:
    calls: list[tuple[str, str, Any]] = []
    answers = {"/api/remote-access/tailscale/logout": (200, {"installed": True})}
    monkeypatch.setattr(_agent_http, "request", _fake_request(calls, answers))
    declined = runner.invoke(remote_group, ["tailscale", "logout"], input="n\n")
    assert declined.exit_code != 0
    assert calls == []
    done = runner.invoke(remote_group, ["tailscale", "logout", "--yes"])
    assert done.exit_code == 0, done.output
    assert calls == [("POST", "/api/remote-access/tailscale/logout", None)]
