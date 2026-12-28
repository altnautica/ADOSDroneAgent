"""Tests for ``ados radio pair --rekey``."""

from __future__ import annotations

import json

import pytest
from click.testing import CliRunner

from ados.cli.main import cli
from tests.cli.fake_station import (
    FLEET,
    NOT_A_STATION,
    FakeStation,
    document,
    install,
    member,
)

BIND = "/api/wfb/pair/local-bind"
PAIRED = {"state": "paired", "fingerprint": "0123456789abcdef", "error": None}


@pytest.fixture
def station(monkeypatch) -> FakeStation:
    fake = install(monkeypatch)
    fake.on("GET", f"{FLEET}/members", document(member(1, "north"), member(3, "south")))
    fake.on("POST", BIND, PAIRED)
    return fake


def run(*args: str, answer: str | None = None):
    return CliRunner().invoke(cli, ["radio", "pair", *args], input=answer)


def test_it_names_every_drone_it_cuts_off_and_asks(station) -> None:
    refused = run("--rekey", answer="n\n")
    assert refused.exit_code == 1
    for shown in ("d01 (north)", "d03 (south)"):
        assert shown in refused.output
    assert station.sent("POST", BIND) == []

    accepted = run("--rekey", answer="y\n")
    assert accepted.exit_code == 0, accepted.output
    assert station.sent("POST", BIND) == [{"role": "gs", "rekey": True}]


def test_json_lists_the_drones_and_changes_nothing_without_yes(station) -> None:
    strands = [
        {"slot": 1, "device_id": "drone-0001", "name": "north"},
        {"slot": 3, "device_id": "drone-0003", "name": "south"},
    ]
    listed = run("--rekey", "--json")
    assert listed.exit_code == 2
    assert json.loads(listed.stdout) == {"rekeyed": False, "strands": strands}
    assert station.sent("POST", BIND) == []

    done = run("--rekey", "--json", "--yes")
    assert done.exit_code == 0, done.output
    assert json.loads(done.stdout) == {"rekeyed": True, "strands": strands, "session": PAIRED}


def test_a_bind_nobody_answers_says_the_key_is_kept(station) -> None:
    station.on("POST", BIND, {"state": "failed", "error": "key transfer timed out"})
    result = run("--rekey", "--yes")
    assert result.exit_code == 1
    assert "keeps the key it had" in result.output


def test_a_fleet_that_cannot_be_listed_is_not_rekeyed(station) -> None:
    station.on("GET", f"{FLEET}/members", NOT_A_STATION)
    result = run("--rekey", "--yes")
    assert result.exit_code == 1
    assert "not a ground station" in result.output
    assert station.sent("POST", BIND) == []


def test_the_flags_belong_to_rekey_alone(station) -> None:
    assert run("--yes").exit_code == 2
    assert run("--rekey", "status").exit_code == 2
    assert "unpair" in run().output
    assert station.calls == []
