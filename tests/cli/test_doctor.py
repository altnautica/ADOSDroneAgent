"""Tests for ``ados doctor``."""

from __future__ import annotations

import json
from dataclasses import replace

import click
import pytest
from click.testing import CliRunner

from ados.cli import _agent_http, _doctor_probe, doctor
from ados.cli._doctor_checks import Facts, WifiAdapter, run_checks, verdict
from ados.cli.main import cli
from tests.cli.fake_station import hotspot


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
    registered_drones=24,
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
        (replace(GROUND, registered_drones=31), "capacity", 3),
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
    one_configured = replace(GROUND, hotspots=(hotspot("a", 36),), configured_radios=(15,))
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
    ("body", "allowed"),
    [
        (None, True),
        ("host: appliance\n", True),
        ("host: personal\n", False),
        ("host: personal\nhotspot: true\n", True),
        ("host: 'personal'\nhotspot: false\n", False),
    ],
)
def test_a_personal_computer_needs_the_hotspot_key(body, allowed) -> None:
    assert _doctor_probe.parse_hotspot_allowed(body) is allowed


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
        (replace(GROUND, registered_drones=31), 3, "degraded"),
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


def test_a_mac_is_refused(monkeypatch) -> None:
    monkeypatch.setattr(doctor.platform, "system", lambda: "Darwin")
    result = CliRunner().invoke(cli, ["doctor"])
    assert result.exit_code == 1
    assert "Linux" in result.output
