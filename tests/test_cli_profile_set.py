"""`ados profile set` switches the units through `ados-supervisor switch-profile`."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
import yaml
from click.testing import CliRunner

from ados.cli import profile as cli_profile
from ados.setup import profile as setup_profile


@pytest.fixture
def files(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    conf = tmp_path / "profile.conf"
    conf.write_text("profile: drone\nchannel: edge\n", encoding="utf-8")
    config = tmp_path / "config.yaml"
    config.write_text("agent:\n  profile: drone\n", encoding="utf-8")
    monkeypatch.setattr(cli_profile, "PROFILE_CONF", str(conf))
    monkeypatch.setattr(cli_profile, "CONFIG_YAML", str(config))
    return tmp_path


def _record_switch(monkeypatch: pytest.MonkeyPatch, result: tuple[bool, str]) -> list[dict]:
    calls: list[dict] = []

    def switch(**kwargs: object) -> tuple[bool, str]:
        calls.append(kwargs)
        return result

    monkeypatch.setattr(setup_profile, "dispatch_profile_switch", switch)
    return calls


def test_set_persists_then_waits_for_the_unit_switch(
    files: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = _record_switch(monkeypatch, (True, "profile switch completed via systemd-run"))
    ran: list[list[str]] = []
    monkeypatch.setattr(
        "subprocess.run", lambda cmd, **_k: ran.append(cmd)  # no direct systemctl
    )

    out = CliRunner().invoke(cli_profile.profile_group, ["set", "ground_station", "--json"])

    assert out.exit_code == 0, out.output
    payload = json.loads(out.output)
    assert payload["ok"] is True
    assert payload["switch"] == {"ok": True, "message": "profile switch completed via systemd-run"}
    assert "restarted_units" not in payload
    assert calls == [{"wait": True}]
    assert ran == [], "the CLI restarts no unit itself"
    conf = yaml.safe_load((files / "profile.conf").read_text(encoding="utf-8"))
    assert conf["profile"] == "ground_station"


def test_a_failed_switch_exits_non_zero(files: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _record_switch(monkeypatch, (False, "profile switch failed (exit 1)"))

    out = CliRunner().invoke(cli_profile.profile_group, ["set", "drone"])

    assert out.exit_code == 1
    assert "profile switch failed (exit 1)" in out.output


def test_no_restart_persists_only(files: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    calls = _record_switch(monkeypatch, (True, "unused"))

    out = CliRunner().invoke(
        cli_profile.profile_group, ["set", "ground_station", "--no-restart", "--json"]
    )

    assert out.exit_code == 0, out.output
    payload = json.loads(out.output)
    assert payload["switch"] is None
    assert payload["restart_hint"] == cli_profile.SWITCH_HINT
    assert calls == []


@pytest.mark.posix
def test_the_waited_switch_runs_the_same_transient_unit(monkeypatch: pytest.MonkeyPatch) -> None:
    import subprocess

    seen: list[tuple[list[str], float]] = []

    def fake_run(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        seen.append((cmd, kwargs["timeout"]))  # type: ignore[arg-type]
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(subprocess, "run", fake_run)
    assert setup_profile.dispatch_profile_switch(wait=True) == (
        True,
        "profile switch completed via systemd-run",
    )
    assert seen == [
        (
            [
                "systemd-run",
                "--unit=ados-profile-switch",
                "--collect",
                "--wait",
                "--quiet",
                "/opt/ados/bin/ados-supervisor",
                "switch-profile",
            ],
            setup_profile.PROFILE_SWITCH_WAIT_S,
        )
    ]
