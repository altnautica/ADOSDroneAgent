"""Tests for ``ados fleet``."""

from __future__ import annotations

import json
import os
import stat
from pathlib import Path

import click
import pytest
from click.testing import CliRunner

from ados.cli import fleet
from ados.cli._fleet_api import pick_drone
from ados.cli.main import cli
from tests.cli.fake_station import (
    FLEET,
    NOT_A_STATION,
    FakeStation,
    document,
    hotspot,
    install,
    member,
)

TOKEN = "ab" * 32
JOIN_FILE = {
    "v": 1,
    "ssid": "ADOS-GS-FIELD",
    "psk": "correct horse",
    "country": "IN",
    "gs_device_id": "ground-0001",
    "gs_addr": "192.168.4.1",
    "gs_key": "0c" * 32,
    "token": TOKEN,
    "expires_at": 1_800_000_000,
    "max_uses": 24,
}


@pytest.fixture
def station(monkeypatch, tmp_path) -> FakeStation:
    monkeypatch.chdir(tmp_path)
    fake = install(monkeypatch)
    fake.on("GET", f"{FLEET}/members", document(member(1, "north"), member(3, "south")))
    fake.on("POST", f"{FLEET}/invite", JOIN_FILE)
    return fake


LEFT = {"confirmed": True, "reason": None, "removed": True}


def run(*args: str):
    return CliRunner().invoke(cli, ["fleet", *args])


def test_invite_writes_a_private_file_and_never_prints_its_secrets(station) -> None:
    for extra in ([], ["--json", "--force"]):
        result = run("invite", "--hours", "6", "--max", "8", *extra)
        assert result.exit_code == 0, result.output
        assert TOKEN not in result.output and "correct horse" not in result.output
    path = Path("ados-join.json")
    assert json.loads(path.read_text()) == JOIN_FILE
    if os.name == "posix":
        assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert station.sent("POST", f"{FLEET}/invite")[0] == {"hours": 6, "max_uses": 8}
    assert json.loads(result.output) == {
        "path": "ados-join.json",
        "ssid": "ADOS-GS-FIELD",
        "country": "IN",
        "gs_device_id": "ground-0001",
        "gs_addr": "192.168.4.1",
        "expires_at": 1_800_000_000,
        "max_uses": 24,
    }


@pytest.mark.parametrize("network", ["hotspot", "router"])
def test_invite_sends_the_network_and_names_the_one_in_the_file(station, network) -> None:
    station.on("POST", f"{FLEET}/invite", {**JOIN_FILE, "ssid": "Field"})
    result = run("invite", "--network", network)
    assert result.exit_code == 0, result.output
    assert station.sent("POST", f"{FLEET}/invite") == [
        {"hours": 24, "max_uses": 24, "network": network}
    ]
    assert 'the passphrase of "Field"' in result.output
    assert "hotspot" not in result.output


def test_invite_refuses_an_unknown_network(station) -> None:
    assert run("invite", "--network", "radio").exit_code == 2
    assert station.calls == []


def test_invite_refuses_to_overwrite_before_it_ends_the_previous_invite(station) -> None:
    Path("ados-join.json").write_text("keep")
    result = run("invite")
    assert result.exit_code == 2
    assert "--force" in result.output
    assert Path("ados-join.json").read_text() == "keep"
    assert station.calls == []


def test_invite_out_takes_a_folder_and_dash_prints_the_file(station) -> None:
    Path("usb").mkdir()
    assert run("invite", "--out", "usb").exit_code == 0
    assert Path("usb/ados-join.json").is_file()
    assert run("invite", "--out", "missing/join.json").exit_code == 2
    result = run("invite", "--out", "-", "--json")
    assert json.loads(result.output) == JOIN_FILE
    assert not Path("ados-join.json").exists()


def test_list_is_ok_when_every_drone_is_connected(station) -> None:
    result = run("list")
    assert result.exit_code == 0, result.output
    assert "d03" in result.output and "WiFi a" in result.output and "-58 dBm" in result.output
    assert len(json.loads(run("list", "--json").output)["members"]) == 2


@pytest.mark.parametrize(
    "doc",
    [
        document(member(1, "north", bearer="none", signal_dbm=None)),
        document(member(1, "north"), hotspots=[hotspot("a", 36, up=False, error="no dongle")]),
    ],
)
def test_list_exits_3_when_something_is_not_right(station, doc) -> None:
    station.on("GET", f"{FLEET}/members", doc)
    assert run("list").exit_code == 3
    assert run("list", "--json").exit_code == 3


ROUTER = {
    "addr": "192.168.50.10",
    "aps": [
        {"bssid": "02:00:00:00:01:01", "down": 0, "drones": 5, "id": "router-020000000101"},
        {"bssid": "02:00:00:00:01:02", "down": 0, "drones": 1, "id": "router-020000000102"},
    ],
    "problem": None,
    "ssid": "Field",
}


def test_list_shows_the_router_and_who_is_on_it(station) -> None:
    on_radio = member(4, "west", bearer="rtl", ap_id=None, group="g1", via_router=True)
    members = (member(1, "north"), member(3, "south", ap_id=None, via_router=True), on_radio)
    station.on("GET", f"{FLEET}/members", {**document(*members), "router": ROUTER})
    result = run("list")
    assert result.exit_code == 0, result.output
    assert (
        'Router "Field": this station is 192.168.50.10, '
        "5 drones on access point 02:00:00:00:01:01, "
        "1 drone on access point 02:00:00:00:01:02\n"
    ) in result.output
    assert "WiFi a" in result.output and "WiFi router" in result.output
    assert "radio g1" in result.output
    assert json.loads(run("list", "--json").output)["router"] == ROUTER


def test_list_exits_3_when_the_router_cannot_be_used(station) -> None:
    broken = {**ROUTER, "addr": None, "aps": [], "problem": "Check the cable."}
    station.on("GET", f"{FLEET}/members", {**document(member(1, "north")), "router": broken})
    result = run("list")
    assert result.exit_code == 3
    assert 'Router "Field": Check the cable.' in result.output
    assert run("list", "--json").exit_code == 3


def test_a_drones_name_cannot_drive_the_terminal(station) -> None:
    station.on("GET", f"{FLEET}/members", document(member(1, "\x1b[2Jevil")))
    assert "\x1b[2J" not in run("list").output


@pytest.mark.parametrize("wanted", ["3", "d03", "D3", "south", "SOUTH", "drone-0003"])
def test_a_drone_is_found_by_slot_name_or_device_id(wanted) -> None:
    members = [member(1, "north"), member(3, "south")]
    assert pick_drone(members, wanted)["slot"] == 3


def test_an_ambiguous_or_unknown_drone_is_a_usage_error(station) -> None:
    # A name that reads as another drone's slot, and one name used twice.
    members = [member(1, "3"), member(3, "twin"), member(4, "twin")]
    for wanted in ("3", "twin", "", "9"):
        with pytest.raises(click.UsageError):
            pick_drone(members, wanted)
    station.on("GET", f"{FLEET}/members", document(*members))
    result = run("rename", "twin", "west")
    assert result.exit_code == 2
    assert "drone-0003" in result.output and "drone-0004" in result.output


SELECT = f"{FLEET}/select"
STICKS_IN_USE = (
    409,
    {"detail": {"error": {"code": "E_STICKS_IN_USE", "message": "An armed drone is flown."}}},
)


def test_list_marks_the_selected_drone(station) -> None:
    doc = {**document(member(1, "north"), member(3, "south")), "selected": "drone-0003"}
    station.on("GET", f"{FLEET}/members", doc)
    output = run("list").output
    assert "d03 *" in output and "d01 *" not in output
    assert "* d03 (south) is selected" in output
    assert json.loads(run("list", "--json").output)["selected"] == "drone-0003"
    station.on("GET", f"{FLEET}/members", {**doc, "selected": None})
    assert "*" not in run("list").output


def test_select_sends_the_drone_or_none(station) -> None:
    station.on("POST", SELECT, {"device_id": "drone-0003"})
    result = run("select", "south")
    assert result.exit_code == 0, result.output
    assert "Selected d03 (south)" in result.output
    assert json.loads(run("select", "d03", "--json").output) == {"device_id": "drone-0003"}
    station.on("POST", SELECT, {"device_id": None})
    result = run("select", "--none")
    assert result.exit_code == 0
    assert "No drone is selected" in result.output
    wanted = {"device_id": "drone-0003", "confirm": False}
    assert station.sent("POST", SELECT) == [wanted, wanted, {"device_id": None, "confirm": False}]


def test_select_none_says_when_the_only_drone_stays_selected(station) -> None:
    station.on("GET", f"{FLEET}/members", document(member(3, "south")))
    station.on("POST", SELECT, {"device_id": "drone-0003"})
    result = run("select", "--none")
    assert result.exit_code == 0
    assert "d03 (south) stays selected" in result.output


@pytest.mark.parametrize("args", [(), ("3", "--none"), ("9",)])
def test_select_needs_one_known_drone_or_none(station, args) -> None:
    assert run("select", *args).exit_code == 2
    assert station.sent("POST", SELECT) == []


@pytest.mark.parametrize("extra", [(), ("--json",)])
def test_select_leaves_a_flown_drone_alone_without_force(station, extra) -> None:
    station.on("POST", SELECT, STICKS_IN_USE)
    result = run("select", "3", *extra)
    assert result.exit_code == 1
    assert "An armed drone is flown." in result.output and "--force" in result.output
    assert [b["confirm"] for b in station.sent("POST", SELECT)] == [False]
    station.on("POST", SELECT, {"device_id": "drone-0003"})
    assert run("select", "3", "--force", *extra).exit_code == 0
    assert station.sent("POST", SELECT)[-1]["confirm"] is True


@pytest.mark.parametrize(("answer", "code", "sent"), [("y", 0, [False, True]), ("n", 1, [False])])
def test_select_asks_in_a_terminal(station, monkeypatch, answer, code, sent) -> None:
    monkeypatch.setattr(fleet, "_can_ask", lambda _as_json: True)
    station.on("POST", SELECT, [STICKS_IN_USE, {"device_id": "drone-0003"}])
    result = CliRunner().invoke(cli, ["fleet", "select", "3"], input=f"{answer}\n")
    assert result.exit_code == code
    assert "An armed drone is flown." in result.output
    assert [b["confirm"] for b in station.sent("POST", SELECT)] == sent


def test_select_reports_any_other_refusal(station) -> None:
    station.on("POST", SELECT, (500, {"detail": "The selection could not be saved."}))
    result = run("select", "3")
    assert result.exit_code == 1
    assert "could not be saved" in result.output and "--force" not in result.output


def test_remove_needs_yes_when_nobody_can_answer(station) -> None:
    station.on("DELETE", f"{FLEET}/members/drone-0003", LEFT)
    assert run("remove", "3").exit_code == 2
    assert station.sent("DELETE", f"{FLEET}/members/drone-0003") == []
    result = run("remove", "3", "--yes", "--json")
    assert result.exit_code == 0
    assert json.loads(result.output) == {"device_id": "drone-0003", **LEFT}
    assert station.sent("DELETE", f"{FLEET}/members/drone-0003") == [None]


def test_remove_exits_3_when_the_drone_did_not_confirm(station) -> None:
    path = f"{FLEET}/members/drone-0003"
    refusal = {"detail": {"error": {"code": "E_DRONE_NOT_HEARD", "message": "It is not heard."}}}
    kept = {"confirmed": False, "reason": "The drone was not heard.", "removed": True}
    station.on("DELETE", path, [(409, refusal), kept])
    result = run("remove", "3", "--yes")
    assert result.exit_code == 1
    assert "It is not heard." in result.output and "--force" in result.output
    result = run("remove", "3", "--yes", "--force")
    assert result.exit_code == 3
    assert "The drone was not heard." in result.output and "reserved" in result.output
    assert station.sent("DELETE", path) == [None, {"force": "true"}]


def test_a_reserved_slot_is_listed_and_released_by_hand(station) -> None:
    kept = {
        "device_id": "drone-0002",
        "name": "east",
        "reason": "The drone was not heard.",
        "removed_at_ms": 1,
        "slot": 2,
    }
    station.on("GET", f"{FLEET}/members", {**document(member(1, "north")), "reserved": [kept]})
    listed = run("list")
    assert listed.exit_code == 3
    assert "d02 (east)" in listed.output and "has not confirmed" in listed.output

    station.on("DELETE", f"{FLEET}/reserved/2", [{"released": True}, {"released": False}])
    assert run("release", "2").exit_code == 2, "nobody can answer the question"
    assert run("release", "1", "--yes").exit_code == 2, "a member's slot is not reserved"
    assert station.sent("DELETE", f"{FLEET}/reserved/2") == []
    assert run("release", "east", "--yes").exit_code == 0
    assert run("release", "2", "--yes").exit_code == 1


def test_remove_fails_when_the_drone_was_already_gone(station) -> None:
    station.on("DELETE", f"{FLEET}/members/drone-0003", {"removed": False})
    assert run("remove", "3", "--yes").exit_code == 1


def test_rename_sends_the_name(station) -> None:
    station.on("PUT", f"{FLEET}/members/drone-0003", member(3, "west"))
    result = run("rename", "south", " west ")
    assert result.exit_code == 0
    assert "west" in result.output
    assert station.sent("PUT", f"{FLEET}/members/drone-0003") == [{"name": "west"}]
    assert json.loads(run("rename", "3", "west", "--json").output)["name"] == "west"


def test_rebalance_exits_3_when_armed_drones_stayed(station) -> None:
    station.on("POST", f"{FLEET}/rebalance", {"moved": ["drone-0001"], "skipped_armed": []})
    result = run("rebalance")
    assert result.exit_code == 0
    assert "d01 (north)" in result.output
    body = {"moved": [], "skipped_armed": ["drone-0003"]}
    station.on("POST", f"{FLEET}/rebalance", body)
    result = run("rebalance")
    assert result.exit_code == 3
    assert "d03 (south)" in result.output
    assert json.loads(run("rebalance", "--json").output) == body


@pytest.mark.parametrize(
    "args",
    [
        ("fleet", "list"),
        ("fleet", "remove", "3", "--yes"),
        ("fleet", "rename", "3", "x"),
        ("fleet", "rebalance"),
        ("fleet", "select", "3"),
        ("fleet", "select", "--none"),
        ("fleet", "invite"),
        ("video", "list"),
        ("video", "focus", "3"),
        ("video", "unfocus", "3"),
        ("video", "tier", "3", "low"),
    ],
)
def test_a_drone_node_is_refused_in_plain_words(station, args) -> None:
    station.on("GET", f"{FLEET}/members", NOT_A_STATION)
    station.on("POST", f"{FLEET}/invite", NOT_A_STATION)
    result = CliRunner().invoke(cli, list(args))
    assert result.exit_code == 1
    assert "not a ground station" in result.output
    assert not Path("ados-join.json").exists()


@pytest.mark.parametrize(
    ("answer", "words"),
    [
        ((409, {"error": "E_X", "detail": "The hotspot is off."}), "The hotspot is off."),
        (
            (409, {"detail": {"error": {"code": "E_ROUTER_NOT_READY", "message": "No cable."}}}),
            "No cable.",
        ),
        ((404, {"detail": "Not Found"}), "ados update"),
        ((500, {"detail": {"error": {"code": "E_Y"}}}), "E_Y"),
    ],
)
def test_a_refusal_is_a_sentence_and_exit_1(station, answer, words) -> None:
    station.on("POST", f"{FLEET}/invite", answer)
    result = run("invite")
    assert result.exit_code == 1
    assert words in result.output
