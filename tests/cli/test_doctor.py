"""Tests for ``ados doctor``."""

from __future__ import annotations

import json
from dataclasses import replace

import click
import pytest
from click.testing import CliRunner

from ados.cli import _agent_http, _doctor_probe, doctor
from ados.cli._doctor_checks import NOT_PAIRED, NOT_SHARED, Facts, WifiAdapter, run_checks, verdict
from ados.cli.main import cli
from tests.cli.fake_station import (
    FLEET,
    NETWORK,
    document,
    hotspot,
    install,
    member,
    router_view,
)


def dongle(iface: str, **changes) -> WifiAdapter:
    fields = {
        "iface": iface,
        "driver": "mt7921u",
        "usb": True,
        "usb_mbps": 5000.0,
        "ap_capable": True,
        "mode": "AP",
        **changes,
    }
    return WifiAdapter(**fields)


STREAMS = frozenset({"d01-grid", "d01-main"})
GROUND = Facts(
    profile="ground-station",
    agent_running=True,
    hotspot_enabled=True,
    country="IN",
    adapters=(dongle("wlan1"), dongle("wlan2")),
    hotspots=(hotspot("a", 36), hotspot("b", 149)),
    registered_drones=26,
    expected_paths=STREAMS,
    media_paths=STREAMS,
)
DRONE = Facts(profile="drone", agent_running=True, hat_ready=True, cameras=("imx708",))


@pytest.mark.parametrize("facts", [GROUND, DRONE])
def test_a_healthy_node_has_nothing_to_fix(facts) -> None:
    checks = run_checks(facts)
    assert {c.state for c in checks} == {"ok"}
    assert verdict(checks) == 0


@pytest.mark.parametrize(
    ("facts", "check_id", "code"),
    [
        (replace(GROUND, hotspot_allowed=False), "hotspot_allowed", 1),
        (replace(GROUND, missing_tools=("hostapd",)), "tools", 1),
        (replace(GROUND, country=None), "country", 1),
        (replace(GROUND, adapters=(), hotspots=(), registered_drones=0), "dongles", 1),
        (replace(GROUND, adapters=(dongle("wlan1", usb_mbps=12.0),)), "usb_speed", 3),
        (replace(GROUND, hotspot_enabled=False), "hotspots", 1),
        (replace(GROUND, hotspots=(hotspot("a", 36), hotspot("b", 149, up=False))), "hotspots", 3),
        (replace(GROUND, hotspots=(hotspot("a", 36, up=False),)), "hotspots", 1),
        (replace(GROUND, registered_drones=27), "capacity", 3),
        (replace(GROUND, media_paths=None), "video_server", 1),
        (replace(GROUND, media_paths=frozenset({"d01-main"})), "video_server", 1),
        (replace(DRONE, cameras=()), "camera", 1),
        (replace(DRONE, hat_ready=False, hat_on_bus=True), "ai_hat", 1),
        (replace(DRONE, hat_ready=False, vision_backend="hailo"), "ai_hat", 1),
    ],
)
def test_each_fault_is_named_once_with_one_fix(facts, check_id, code) -> None:
    checks = run_checks(facts)
    faulty = [c for c in checks if c.fix]
    assert faulty and check_id in {c.id for c in faulty}
    assert verdict(checks) == code
    for check in faulty:
        assert check.state in ("warn", "fail")
        assert "\n" not in check.fix
    if check_id != "dongles":
        assert len(faulty) == 1


def test_a_second_dongle_without_a_hotspot_is_a_warning() -> None:
    checks = {c.id: c for c in run_checks(replace(GROUND, hotspots=(hotspot("a", 36),)))}
    assert checks["hotspots"].state == "warn"
    one_configured = replace(GROUND, hotspots=(hotspot("a", 36),), configured_radios=(13,))
    assert {c.id: c for c in run_checks(one_configured)}["hotspots"].state == "ok"


def test_a_stopped_agent_is_the_only_fault_it_causes() -> None:
    idle = tuple(replace(a, mode="managed") for a in GROUND.adapters)
    stopped = replace(
        GROUND,
        agent_running=False,
        adapters=idle,
        hotspots=None,
        expected_paths=None,
        media_paths=None,
    )
    assert [c.id for c in run_checks(stopped) if c.fix] == ["agent"]


def test_a_long_range_radio_is_not_a_hotspot_dongle() -> None:
    radio = dongle("wlan3", driver="8812eu", long_range=True, mode="monitor")
    checks = {c.id: c for c in run_checks(replace(GROUND, adapters=(radio,)))}
    assert checks["dongles"].state == "fail"


# --- the fleet router -----------------------------------------------------------


ROUTER = Facts(
    profile="ground-station",
    agent_running=True,
    country="IN",
    router_enabled=True,
    router=router_view(),
    router_invited=True,
    paired=True,
    personal=True,
    share_on_lan=True,
    expected_paths=STREAMS,
    media_paths=STREAMS,
)
CABLE = (
    "No wired port has an address from the router. "
    "Check the cable between the router and this computer."
)
SEVERAL = "Several wired ports are connected. Choose the one the router is on."
MOVED = (
    "This computer's address on the router changed from 192.168.50.10 to 192.168.50.11. "
    "Reserve 192.168.50.10 for it in the router."
)
PORTS = [
    {"addr": "192.168.50.10", "mac": "02:00:00:00:00:0a", "name": "eno1"},
    {"addr": "192.168.60.10", "mac": "02:00:00:00:00:0b", "name": "eno2"},
]
HOTSPOT_CHECKS = {"hotspot_allowed", "tools", "dongles", "usb_speed", "hotspots", "capacity"}


def by_id(facts: Facts):
    return {c.id: c for c in run_checks(facts)}


def test_the_hotspot_checks_are_skipped_when_only_the_router_is_on() -> None:
    # None of what a hotspot needs is there, and none of it is missed.
    checks = by_id(replace(ROUTER, hotspot_allowed=False, missing_tools=("hostapd",)))
    skipped = {i for i, c in checks.items() if c.state == "skip"}
    assert skipped == HOTSPOT_CHECKS
    assert {checks[i].detail for i in skipped} == {"Drones use the router."}
    assert verdict(list(checks.values())) == 0


def test_the_long_range_radios_usb_speed_is_checked_with_only_the_router_on() -> None:
    radio = dongle("wlan3", long_range=True, mode="monitor")
    unused = dongle("wlan1", usb_mbps=12.0)
    speed = by_id(replace(ROUTER, adapters=(radio, unused)))["usb_speed"]
    assert speed.state == "ok" and "wlan3" in speed.detail
    slow = replace(ROUTER, adapters=(replace(radio, usb_mbps=12.0), unused))
    speed = by_id(slow)["usb_speed"]
    assert speed.state == "warn"
    assert "wlan3" in speed.detail and "wlan1" not in speed.detail
    assert by_id(replace(ROUTER, adapters=(unused,)))["usb_speed"].state == "skip"


def test_a_computer_that_is_not_shared_is_named_once() -> None:
    """The station names it as the router's problem, with a way out of its own."""
    closed = router_view(addr=None, iface=None, problem=f"{NOT_SHARED} Switch it on again.")
    checks = by_id(replace(ROUTER, router=closed, personal=True, share_on_lan=False))
    assert [c.id for c in checks.values() if NOT_SHARED in c.detail] == ["share_on_lan"]
    assert checks["share_on_lan"].state == "fail"
    assert checks["router"].state == "skip"


def test_the_hotspot_checks_run_beside_the_router() -> None:
    both = replace(GROUND, router_enabled=True, router=router_view(), paired=True)
    checks = by_id(both)
    assert {checks[i].state for i in HOTSPOT_CHECKS} == {"ok"}
    assert by_id(replace(both, missing_tools=("iw",)))["tools"].state == "fail"
    assert set(checks) - set(by_id(GROUND)) == {
        "router",
        "router_address",
        "paired",
        "share_on_lan",
    }


@pytest.mark.parametrize(
    ("changes", "check_id", "state", "detail", "fix"),
    [
        ({}, "router", "ok", "192.168.50.10 on port eno1", None),
        ({"router": router_view(addr=None, problem=CABLE)}, "router", "fail", CABLE, "Correct"),
        (
            {"router": router_view(addr=None, problem=SEVERAL, ports=PORTS)},
            "router",
            "fail",
            SEVERAL,
            "02:00:00:00:00:0a or 02:00:00:00:00:0b",
        ),
        (
            {"router": router_view(addr=None, problem="Not set up.", passphrase_set=False)},
            "router",
            "fail",
            "Not set up.",
            "--pass-file FILE",
        ),
        (
            {"router": None, "router_error": "It cannot be read."},
            "router",
            "fail",
            "It cannot be read.",
            "ados logs",
        ),
        ({}, "router_address", "ok", "did not change", None),
        ({"router_invited": False}, "router_address", "skip", "No join file was made", None),
        (
            {"router": router_view(addr="192.168.50.11", warnings=[MOVED])},
            "router_address",
            "warn",
            MOVED,
            "Reserve",
        ),
        ({"router": None}, "router_address", "skip", "no address", None),
        ({}, "paired", "ok", "paired", None),
        ({"paired": False}, "paired", "fail", NOT_PAIRED, "http://localhost:8080"),
        ({"paired": None}, "paired", "skip", "Could not read", None),
        ({}, "share_on_lan", "ok", "can reach", None),
        ({"share_on_lan": False}, "share_on_lan", "fail", "only itself", "network router set"),
        ({"personal": False}, "share_on_lan", "skip", "personal computer", None),
    ],
)
def test_each_router_check(changes, check_id, state, detail, fix) -> None:
    checks = by_id(replace(ROUTER, **changes))
    check = checks[check_id]
    assert check.state == state
    assert detail in check.detail
    # One fault, one fix.
    assert [c.id for c in checks.values() if c.fix] == ([check_id] if fix else [])
    assert fix is None or fix in check.fix


# --- probes -------------------------------------------------------------------


PHY_INFO = """Wiphy phy1
\tSupported interface modes:
\t\t * managed
\t\t * AP
\t\t * AP/VLAN
\tBand 2:
"""


def test_ap_support_is_read_exactly() -> None:
    assert _doctor_probe.parse_ap_support(PHY_INFO) is True
    assert _doctor_probe.parse_ap_support(PHY_INFO.replace("\t\t * AP\n", "")) is False
    assert _doctor_probe.parse_ap_support(None) is None
    assert _doctor_probe.parse_ap_support("command failed") is None


def test_interface_modes_and_ribbon_cameras_are_parsed() -> None:
    iw_dev = "phy#1\n\tInterface wlan1\n\t\tifindex 4\n\t\ttype AP\n\tInterface wlan2\n\t\ttype managed\n"
    assert _doctor_probe.parse_modes(iw_dev) == {"wlan1": "AP", "wlan2": "managed"}
    listing = (
        "Available cameras\n-----------------\n"
        "0 : imx708 [4608x2592 10-bit RGGB] (/base/axi/imx708@1a)\n"
        "    Modes: 'SRGGB10_CSI2P' : 1536x864 [120.13 fps]\n"
    )
    assert _doctor_probe.parse_ribbon_cameras(listing) == ["imx708"]
    assert _doctor_probe.parse_ribbon_cameras("No cameras available!") == []


@pytest.mark.parametrize(
    ("body", "personal", "allowed"),
    [
        (None, False, True),
        ("host: appliance\n", False, True),
        ("host: personal\n", True, False),
        ("host: personal\nhotspot: true\n", True, True),
        ("host: 'personal'\nhotspot: false\n", True, False),
    ],
)
def test_a_personal_computer_needs_the_hotspot_key(body, personal, allowed) -> None:
    assert _doctor_probe.parse_host(body) == (personal, allowed)


def _plug(sys_dir, iface: str, vendor: str, product: str, speed: str, driver: str) -> None:
    usb = sys_dir / "devices/usb2" / iface
    interface = usb / "1.0"
    interface.mkdir(parents=True)
    for name, value in (("idVendor", vendor), ("idProduct", product), ("speed", speed)):
        (usb / name).write_text(f"{value}\n")
    drivers = sys_dir / "bus/usb/drivers" / driver
    drivers.mkdir(parents=True, exist_ok=True)
    (interface / "driver").symlink_to(drivers)
    net = sys_dir / "class/net" / iface
    (net / "phy80211").mkdir(parents=True)
    (net / "phy80211/name").write_text(f"phy-{iface}\n")
    (net / "device").symlink_to(interface)


def test_adapters_are_read_from_sysfs(monkeypatch, tmp_path) -> None:
    _plug(tmp_path, "wlan1", "0e8d", "7961", "480", "mt7921u")
    _plug(tmp_path, "wlan2", "0bda", "a81a", "5000", "rtl8xxxu")
    (tmp_path / "class/net/eth0").mkdir()
    monkeypatch.setattr(_doctor_probe, "SYS", tmp_path)
    monkeypatch.setattr(
        _doctor_probe,
        "_run",
        lambda *argv: PHY_INFO if argv[1] == "phy" else "\tInterface wlan1\n\t\ttype AP\n",
    )
    hosting, radio = _doctor_probe.wifi_adapters()
    assert hosting == dongle("wlan1", usb_mbps=480.0)
    # Known by its USB id, whatever driver took it.
    assert radio.long_range and radio.mode is None


# --- the command ----------------------------------------------------------------


@pytest.fixture
def linux(monkeypatch):
    monkeypatch.setattr(doctor.platform, "system", lambda: "Linux")
    monkeypatch.setattr(_doctor_probe, "require_access", lambda: None)
    return monkeypatch


@pytest.mark.parametrize(
    ("facts", "code", "result_word"),
    [
        (GROUND, 0, "ok"),
        (replace(GROUND, country=None), 1, "failed"),
        (replace(GROUND, registered_drones=27), 3, "degraded"),
    ],
)
def test_the_exit_code_and_json_agree(linux, facts, code, result_word) -> None:
    linux.setattr(_doctor_probe, "collect", lambda: facts)
    result = CliRunner().invoke(cli, ["doctor", "--json"])
    assert result.exit_code == code
    data = json.loads(result.output)
    assert data["result"] == result_word
    assert set(data["checks"][0]) == {"id", "title", "state", "detail", "fix"}
    text = CliRunner().invoke(cli, ["doctor"])
    assert text.exit_code == code
    for check in run_checks(facts):
        if check.fix:
            assert text.output.count(check.fix) == 1


def test_it_runs_end_to_end_while_the_agent_is_stopped(linux, tmp_path) -> None:
    def refuse(*_args, **_kwargs):
        raise click.ClickException("Agent is not running")

    config = tmp_path / "config.yaml"
    config.write_text(
        "agent:\n  profile: ground_station\n"
        "network:\n  hotspot:\n    enabled: true\n"
        "  regulatory:\n    mode: region\n    region: in\n"
    )
    fleet = tmp_path / "fleet.json"
    fleet.write_text('{"1": {"slot": 1, "device_id": "drone-0001", "lan": {"api_key": "k3y"}}}')
    for name, value in (
        ("CONFIG_YAML", config),
        ("FLEET_JSON", fleet),
        ("HOST_CONF", tmp_path / "host.conf"),
        ("MEDIA_KEY", tmp_path / "absent"),
        ("PAIRING_JSON", tmp_path / "pairing.json"),
        ("INVITE_JSON", tmp_path / "invite.json"),
        ("SYS", tmp_path),
        ("_run", lambda *_argv: None),
    ):
        linux.setattr(_doctor_probe, name, value)
    linux.setattr(_agent_http, "call", refuse)
    result = CliRunner().invoke(cli, ["doctor", "--json"])
    assert result.exit_code == 1, result.output
    states = {c["id"]: c["state"] for c in json.loads(result.output)["checks"]}
    assert states["agent"] == "fail"
    assert states["country"] == "ok"
    assert states["dongles"] == "fail"
    assert states["video_server"] == "skip"
    assert "k3y" not in result.output


def test_the_router_and_its_drones_are_read(linux, tmp_path) -> None:
    config = tmp_path / "config.yaml"
    config.write_text(
        "agent:\n  profile: ground_station\nhost:\n  share_on_lan: true\n"
        "network:\n  fleet_router:\n    enabled: true\n    ssid: Field\n"
    )
    pairing = tmp_path / "pairing.json"
    pairing.write_text('{"paired": true, "api_key": "k3y"}')
    host = tmp_path / "host.conf"
    host.write_text("host: personal\n")
    fleet = tmp_path / "fleet.json"
    fleet.write_text(
        '{"1": {"lan": {"addr": "192.168.4.21"}}, "2": {"lan": {"addr": "192.168.50.21"}}}'
    )
    invite = tmp_path / "invite.json"
    invite.write_text('{"gs_addr": "192.168.50.10"}')
    for name, value in (
        ("CONFIG_YAML", config),
        ("PAIRING_JSON", pairing),
        ("INVITE_JSON", invite),
        ("HOST_CONF", host),
        ("FLEET_JSON", fleet),
        ("MEDIA_KEY", tmp_path / "absent"),
        ("SYS", tmp_path),
        ("_run", lambda *_argv: None),
        ("_agent_answers", lambda: True),
    ):
        linux.setattr(_doctor_probe, name, value)
    station = install(linux)
    members = document(member(1, "north"), member(2, "south", ap_id=None, via_router=True))
    station.on("GET", f"{FLEET}/members", members)
    station.on("GET", f"{NETWORK}/fleet-router", router_view())
    facts = _doctor_probe.collect()
    assert facts.router_enabled and facts.router == router_view()
    assert facts.paired and facts.personal and facts.share_on_lan
    assert facts.registered_drones == 1, "a drone on the router takes no room on a hotspot"
    assert facts.router_invited and facts.router_error is None

    # The agent answers, but not about the router.
    message = "The router's settings cannot be read."
    refusal = {"detail": {"error": {"code": "E_ROUTER_UNREADABLE", "message": message}}}
    station.on("GET", f"{NETWORK}/fleet-router", (500, refusal))
    invite.write_text('{"gs_addr": "192.168.4.1"}')
    failed = _doctor_probe.collect()
    assert failed.router is None and failed.router_error == message
    assert not failed.router_invited
    result = CliRunner().invoke(cli, ["doctor"])
    assert result.exit_code == 1 and message in result.output

    linux.setattr(_doctor_probe, "_agent_answers", lambda: False)
    pairing.write_text("{")
    stopped = _doctor_probe.collect()
    assert stopped.router is None and stopped.router_error is None and stopped.paired is None
    checks = by_id(stopped)
    assert checks["router"].state == "skip"
    assert stopped.registered_drones == 1
    pairing.unlink()
    assert _doctor_probe.collect().paired is False


def test_a_mac_is_refused(monkeypatch) -> None:
    monkeypatch.setattr(doctor.platform, "system", lambda: "Darwin")
    result = CliRunner().invoke(cli, ["doctor"])
    assert result.exit_code == 1
    assert "Linux" in result.output
