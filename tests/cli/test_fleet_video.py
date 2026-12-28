"""Tests for ``ados video``."""

from __future__ import annotations

import json

import click
import pytest
from click.testing import CliRunner

from ados.cli import video
from ados.cli.main import cli
from tests.cli.fake_station import FLEET, FakeStation, document, install, member

FOCUS = f"{FLEET}/focus"


def granted(**changes):
    return {
        "device_id": "drone-0003",
        "granted": True,
        "tier": "main",
        "reason": None,
        "released": [],
        **changes,
    }


@pytest.fixture
def station(monkeypatch) -> FakeStation:
    fake = install(monkeypatch)
    fake.on("GET", f"{FLEET}/members", document(member(1, "north"), member(3, "south")))
    fake.on("POST", FOCUS, granted())
    fake.on("DELETE", FOCUS, {"released": True})
    return fake


def sleep_for(monkeypatch, renewals: int) -> None:
    """Press Ctrl-C after ``renewals`` renewals."""
    left = iter(range(renewals))

    def fake_sleep(_seconds: float) -> None:
        if next(left, None) is None:
            raise KeyboardInterrupt

    monkeypatch.setattr(video.time, "sleep", fake_sleep)


def run(*args: str):
    return CliRunner().invoke(cli, ["video", *args])


def test_list_shows_each_drones_picture(station) -> None:
    result = run("list")
    assert result.exit_code == 0, result.output
    assert "live" in result.output and "800 kbps" in result.output
    data = json.loads(run("list", "--json").output)
    assert data["focus_max"] == 4
    assert [d["picture"] for d in data["drones"]] == ["live", "live"]


@pytest.mark.parametrize(("age", "picture"), [(None, "none"), (9000, "frozen")])
def test_list_exits_3_when_a_picture_is_missing_or_frozen(station, age, picture) -> None:
    silent = member(1, "north", video={"grid_kbps": None, "last_frame_age_ms": age})
    station.on("GET", f"{FLEET}/members", document(silent))
    result = run("list", "--json")
    assert result.exit_code == 3
    assert json.loads(result.output)["drones"][0]["picture"] == picture


def test_focus_renews_until_ctrl_c_and_then_lets_go(station, monkeypatch) -> None:
    sleep_for(monkeypatch, 2)
    result = run("focus", "d03")
    assert result.exit_code == 0, result.output
    holds = station.sent("POST", FOCUS)
    assert len(holds) == 3
    assert {h["device_id"] for h in holds} == {"drone-0003"}
    assert len({h["holder"] for h in holds}) == 1
    assert station.sent("DELETE", FOCUS) == [
        {"device_id": "drone-0003", "holder": holds[0]["holder"]}
    ]


def test_focus_outlasts_a_silent_ground_station(station, monkeypatch) -> None:
    down = click.ClickException("Agent is not running.")
    station.on("POST", FOCUS, [granted(), down, down, granted()])
    sleep_for(monkeypatch, 4)
    result = run("focus", "3")
    assert result.exit_code == 0
    assert result.output.count("Still trying") == 1
    assert "answers again" in result.output


def test_a_lost_focus_exits_3(station, monkeypatch) -> None:
    station.on("POST", FOCUS, [granted(), granted(granted=False, reason="four are in focus")])
    sleep_for(monkeypatch, 5)
    result = run("focus", "3")
    assert result.exit_code == 3
    assert "four are in focus" in result.output


def test_a_refused_focus_exits_1(station) -> None:
    station.on("POST", FOCUS, granted(granted=False, reason="not enough radio capacity"))
    result = run("focus", "3")
    assert result.exit_code == 1
    assert "not enough radio capacity" in result.output


def test_focus_with_a_time_returns_at_once_and_unfocus_ends_it(station) -> None:
    station.on("POST", FOCUS, granted(released=["drone-0001"]))
    result = run("focus", "3", "--ttl", "60")
    assert result.exit_code == 0
    assert "d01 (north)" in result.output
    (hold,) = station.sent("POST", FOCUS)
    assert hold["ttl_s"] == 60
    assert station.sent("DELETE", FOCUS) == []
    result = run("unfocus", "3", "--json")
    assert result.exit_code == 0
    assert json.loads(result.output) == {
        "device_id": "drone-0003",
        "released": True,
        "held_elsewhere": False,
    }
    assert station.sent("DELETE", FOCUS)[0]["holder"] == hold["holder"]
    assert run("focus", "3", "--ttl", "999").exit_code == 2


def test_unfocus_says_when_somebody_else_holds_it(station) -> None:
    station.on("DELETE", FOCUS, {"released": False})
    assert run("unfocus", "3").exit_code == 0
    station.on("GET", f"{FLEET}/members", document(member(3, "south", focus=True)))
    assert run("unfocus", "3").exit_code == 3


def test_tier_fixes_the_size_and_auto_gives_it_back(station) -> None:
    station.on("POST", f"{FLEET}/tier", member(3, "south", tier="low", tier_pinned=True))
    result = run("tier", "south", "low", "--json")
    assert result.exit_code == 0
    assert json.loads(result.output)["tier"] == "low"
    assert run("tier", "south", "auto").exit_code == 0
    assert station.sent("POST", f"{FLEET}/tier") == [
        {"device_id": "drone-0003", "tier": "low"},
        {"device_id": "drone-0003", "tier": None},
    ]
    assert run("tier", "south", "main").exit_code == 2


def test_a_tier_for_an_offline_drone_exits_3(station) -> None:
    offline = member(3, "south", bearer="none")
    station.on("GET", f"{FLEET}/members", document(offline))
    station.on("POST", f"{FLEET}/tier", offline)
    result = run("tier", "3", "low")
    assert result.exit_code == 3
    assert "offline" in result.output
