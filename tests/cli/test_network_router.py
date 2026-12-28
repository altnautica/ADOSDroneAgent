"""Tests for ``ados network router``."""

from __future__ import annotations

import json

import click
import pytest
from click.testing import CliRunner

from ados.cli.main import cli
from tests.cli.fake_station import NETWORK, NOT_A_STATION, FakeStation, install, router_view

ROUTER = f"{NETWORK}/fleet-router"
SECRET = "correct horse"
OFF = router_view(enabled=False, addr=None, iface=None)


@pytest.fixture
def station(monkeypatch) -> FakeStation:
    fake = install(monkeypatch)
    fake.on("GET", ROUTER, router_view())
    fake.on("PUT", ROUTER, router_view())
    return fake


@pytest.fixture
def pass_file(tmp_path) -> str:
    path = tmp_path / "pass"
    path.write_text(f"{SECRET}\n")
    return str(path)


def run(*args: str):
    return CliRunner().invoke(cli, ["network", "router", *args])


def test_show_names_the_router_the_address_and_the_port(station) -> None:
    result = run("show")
    assert result.exit_code == 0, result.output
    assert '"Field" is switched on' in result.output
    assert "192.168.50.10. Reserve this address in the router." in result.output
    assert "Port: eno1, found automatically" in result.output
    assert json.loads(run("show", "--json").output) == router_view()
    station.on("GET", ROUTER, router_view(interface="02:00:00:00:00:0a"))
    assert "eno1, chosen by its MAC address 02:00:00:00:00:0a" in run("show").output


def test_show_prints_the_problem_and_exits_3(station) -> None:
    station.on("GET", ROUTER, router_view(addr=None, iface=None, problem="Check the cable."))
    result = run("show")
    assert result.exit_code == 3
    assert "Check the cable." in result.output and "Reserve" not in result.output
    assert "--port" not in result.output, "there is only one port"
    assert run("show", "--json").exit_code == 3


def test_show_lists_the_ports_to_choose_from(station) -> None:
    ports = [
        {"addr": "192.168.50.10", "mac": "02:00:00:00:00:0a", "name": "eno1"},
        {"addr": None, "mac": "02:00:00:00:00:0b", "name": "eno2"},
    ]
    unsure = router_view(addr=None, iface=None, problem="Choose the port.", ports=ports)
    station.on("GET", ROUTER, unsure)
    output = run("show").output
    assert "02:00:00:00:00:0a" in output and "02:00:00:00:00:0b" in output
    assert "set --port MAC" in output


def test_a_switched_off_router_is_not_a_fault_and_says_what_it_needs(station) -> None:
    station.on("GET", ROUTER, OFF)
    result = run("show")
    assert result.exit_code == 0
    assert "switched off" in result.output
    assert result.output.endswith("sudo ados network router set\n")
    station.on("GET", ROUTER, {**OFF, "ssid": "", "passphrase_set": False})
    output = run("show").output
    assert "No passphrase is saved." in output and "--ssid NAME --pass-file FILE" in output


def test_set_sends_what_was_given_and_shows_the_answer_without_a_second_call(
    station, pass_file
) -> None:
    mac = "02:00:00:00:00:0a"
    for extra in ([], ["--json"]):
        result = run("set", "--ssid", "Field", "--pass-file", pass_file, "--port", mac, *extra)
        assert result.exit_code == 0, result.output
        assert "192.168.50.10" in result.output and SECRET not in result.output
    sent = {"enabled": True, "ssid": "Field", "passphrase": SECRET, "interface": mac}
    assert station.calls == [("PUT", ROUTER, sent)] * 2


@pytest.mark.parametrize(
    ("args", "sent"),
    [
        ((), {}),
        (("--ssid", "Other"), {"ssid": "Other"}),
        (("--port", ""), {"interface": ""}),
    ],
)
def test_set_leaves_out_what_was_not_given(station, args, sent) -> None:
    assert run("set", *args).exit_code == 0
    assert station.sent("PUT", ROUTER) == [{"enabled": True, **sent}]


def test_set_takes_the_passphrase_alone(station, pass_file) -> None:
    assert run("set", "--pass-file", pass_file).exit_code == 0
    assert station.sent("PUT", ROUTER) == [{"enabled": True, "passphrase": SECRET}]


def test_set_shows_a_missing_cable_and_the_warnings_at_once(station) -> None:
    answer = router_view(
        addr=None, iface=None, problem="Check the cable.", warnings=["Create a new join file."]
    )
    station.on("PUT", ROUTER, answer)
    result = run("set", "--ssid", "Field")
    assert result.exit_code == 3
    assert "Check the cable." in result.output and "Create a new join file." in result.output


def test_set_refuses_an_unusable_name_or_file_before_it_asks(station, tmp_path) -> None:
    short = tmp_path / "short"
    short.write_text("shorty\n")
    for args in (("--ssid", ""), ("--pass-file", str(short)), ("--pass-file", "missing")):
        result = run("set", *args)
        assert result.exit_code == 2, result.output
        assert "shorty" not in result.output
    assert station.calls == []


def test_off_switches_it_off_and_nothing_else(station) -> None:
    station.on("PUT", ROUTER, OFF)
    result = run("off")
    assert result.exit_code == 0
    assert "switched off" in result.output
    assert json.loads(run("off", "--json").output) == OFF
    assert station.sent("PUT", ROUTER) == [{"enabled": False}] * 2


@pytest.mark.parametrize(
    ("answer", "words"),
    [
        (
            (400, {"detail": {"error": {"code": "E_ROUTER_INVALID_CONFIG", "message": "No."}}}),
            "No.",
        ),
        (
            (500, {"detail": {"error": {"code": "E_ROUTER_SAVE_FAILED", "message": "Full."}}}),
            "Full.",
        ),
        (NOT_A_STATION, "not a ground station"),
        ((404, {"detail": "Not Found"}), "ados update"),
        (click.ClickException("Agent is not running"), "Agent is not running"),
    ],
)
def test_a_refusal_is_a_sentence_and_exit_1(station, pass_file, answer, words) -> None:
    station.on("GET", ROUTER, answer)
    station.on("PUT", ROUTER, answer)
    for args in (("show",), ("set", "--pass-file", pass_file), ("off",)):
        result = run(*args)
        assert result.exit_code == 1
        assert words in result.output and SECRET not in result.output
