"""Tests for ``ados network hotspot``."""

from __future__ import annotations

import json

import pytest
from click.testing import CliRunner

from ados.cli.main import cli
from tests.cli.fake_station import NETWORK, NOT_A_STATION, FakeStation, install

AP = f"{NETWORK}/ap"


def radio(radio_id: str, channel: int, **changes):
    return {
        "id": radio_id,
        "match": "",
        "channel": channel,
        "width_mhz": 80,
        "standard": "ac",
        "max_stations": 13,
        "iface": f"wlan{radio_id}",
        "bssid": None,
        "up": True,
        "error": None,
        "clients": [],
        **changes,
    }


def ap(*radios, **changes):
    return {
        "enabled": True,
        "running": True,
        "ssid": "ADOS-GS-FIELD",
        "gateway": "192.168.4.1",
        "connected_clients": [],
        "radios": list(radios),
        **changes,
    }


BOTH = ap(radio("a", 36, clients=["02:00:00:00:00:01"]), radio("b", 149))


@pytest.fixture
def station(monkeypatch) -> FakeStation:
    fake = install(monkeypatch)
    fake.on("GET", NETWORK, {"ap": BOTH})
    fake.on("PUT", AP, BOTH)
    fake.on("PUT", "/api/config", {"status": "ok"})
    return fake


def run(*args: str):
    return CliRunner().invoke(cli, ["network", "hotspot", *args])


def test_status_is_ok_when_every_radio_runs(station) -> None:
    result = run("status")
    assert result.exit_code == 0, result.output
    assert "ADOS-GS-FIELD" in result.output and "1 of 13" in result.output
    assert json.loads(run("status", "--json").output) == BOTH


def test_status_exits_3_when_switched_on_and_not_fully_up(station) -> None:
    broken = ap(radio("a", 36), radio("b", 149, up=False, error="the dongle is gone"))
    station.on("GET", NETWORK, {"ap": broken})
    result = run("status")
    assert result.exit_code == 3
    assert "the dongle is gone" in result.output
    station.on("GET", NETWORK, {"ap": ap()})
    assert run("status").exit_code == 3


def test_a_switched_off_hotspot_is_not_a_fault(station) -> None:
    off = ap(radio("a", 36, up=False, clients=None), enabled=False, running=False)
    station.on("PUT", AP, off)
    result = run("off")
    assert result.exit_code == 0
    assert "switched off" in result.output
    assert run("on", "--json").exit_code == 0
    assert station.sent("PUT", AP) == [{"enabled": False}, {"enabled": True}]


def test_set_changes_one_radio_and_keeps_the_others(station) -> None:
    result = run("set", "--radio", "b", "--channel", "157", "--width", "40", "--standard", "ax")
    assert result.exit_code == 0, result.output
    (sent,) = station.sent("PUT", AP)
    kept = {"match": "", "max_stations": 13}
    assert sent == {
        "radios": [
            {"id": "a", "channel": 36, "width_mhz": 80, "standard": "ac", **kept},
            {"id": "b", "channel": 157, "width_mhz": 40, "standard": "ax", **kept},
        ]
    }


def test_set_sends_name_passphrase_and_country_and_prints_no_passphrase(station, tmp_path) -> None:
    secret = tmp_path / "pass"
    secret.write_text("correct horse\n")
    args = ("set", "--ssid", "ADOS-GS-NEW", "--pass-file", str(secret), "--country", "in")
    result = run(*args)
    assert result.exit_code == 0, result.output
    assert "correct horse" not in result.output
    assert station.sent("PUT", AP) == [{"ssid": "ADOS-GS-NEW", "passphrase": "correct horse"}]
    assert station.sent("PUT", "/api/config") == [
        {
            "changes": [
                {"key": "network.regulatory.mode", "value": "region"},
                {"key": "network.regulatory.region", "value": "IN"},
            ]
        }
    ]


@pytest.mark.parametrize(
    "args",
    [
        (),
        ("--channel", "44"),
        ("--radio", "c", "--channel", "44"),
        ("--radio", "a"),
        ("--country", "IND"),
        ("--width", "160"),
        ("--ssid", ""),
        ("--auto", "--radio", "a"),
        ("--auto", "--channel", "44"),
        ("--auto", "--width", "40"),
        ("--auto", "--standard", "ac"),
        ("--auto", "--max-stations", "10"),
    ],
)
def test_set_refuses_a_command_it_cannot_carry_out(station, args) -> None:
    result = run("set", *args)
    assert result.exit_code == 2, result.output
    assert not [c for c in station.calls if c[0] == "PUT"]


def test_set_auto_clears_the_radio_list_and_says_what_that_means(station) -> None:
    result = run("set", "--auto")
    assert result.exit_code == 0, result.output
    assert result.output.count("Automatic:") == 1
    result = run("set", "--auto", "--ssid", "ADOS-GS-NEW", "--json")
    assert json.loads(result.output) == BOTH
    assert station.sent("PUT", AP) == [{"radios": []}, {"radios": [], "ssid": "ADOS-GS-NEW"}]


def test_set_refuses_a_short_passphrase_without_showing_it(station, tmp_path) -> None:
    secret = tmp_path / "pass"
    secret.write_text("shorty\n")
    result = run("set", "--pass-file", str(secret))
    assert result.exit_code == 2
    assert "shorty" not in result.output


def test_the_agents_refusal_is_shown_and_exits_1(station) -> None:
    message = "Channel 52 is shared with weather radar. Use 36-48 or 149-165."
    body = {"detail": {"error": {"code": "E_AP_INVALID_CONFIG", "message": message}}}
    station.on("PUT", AP, (400, body))
    result = run("set", "--radio", "a", "--channel", "52")
    assert result.exit_code == 1
    assert message in result.output


def test_clients_lists_them_and_exits_3_when_a_radio_was_not_read(station) -> None:
    result = run("clients")
    assert result.exit_code == 0
    assert "02:00:00:00:00:01" in result.output
    station.on("GET", NETWORK, {"ap": ap(radio("a", 36, clients=None))})
    result = run("clients", "--json")
    assert result.exit_code == 3
    assert json.loads(result.output) == {"clients": [], "unread_radios": ["a"]}


@pytest.mark.parametrize("args", [("status",), ("on",), ("clients",), ("set", "--country", "IN")])
def test_a_drone_node_is_refused_and_keeps_its_country(station, args) -> None:
    station.on("GET", NETWORK, NOT_A_STATION)
    station.on("PUT", AP, NOT_A_STATION)
    result = run(*args)
    assert result.exit_code == 1
    assert "not a ground station" in result.output
    assert station.sent("PUT", "/api/config") == []


def test_what_the_station_warns_of_is_printed(station) -> None:
    warned = ap(radio("a", 36), pending="It waits.", warnings=["Create a new join file."])
    station.on("PUT", AP, warned)
    result = run("set", "--ssid", "ADOS-GS-NEW")
    assert result.exit_code == 0, result.output
    assert "It waits." in result.output and "Create a new join file." in result.output
