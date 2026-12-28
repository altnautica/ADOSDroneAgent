"""What ``ados doctor`` reads from the machine: sysfs, ``iw``, the saved
configuration and, when it answers, the running agent.

Every probe is read-only and bounded, and answers ``None`` or nothing when it
cannot tell. None of them needs the agent.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
from pathlib import Path
from typing import Any

import click
import httpx

from ados.cli import _agent_http
from ados.cli._doctor_checks import DEFAULT_STATIONS, Facts, WifiAdapter
from ados.cli._fleet_api import FLEET, GROUND_STATION, rows, slot_tag, station_call
from ados.core.config.writer import read_config_mapping
from ados.core.paths import ADOS_ETC_DIR, ADOS_RUN_DIR, CONFIG_YAML, PAIRING_JSON
from ados.core.profile import _read_profile_conf_value, canonical_profile, normalize_profile
from ados.services.wfb._wfb_tables_generated import (
    WFB_COMPATIBLE,
    WFB_COMPATIBLE_DRIVERS,
    WFB_DENY_DRIVER_PREFIXES,
    WFB_DENY_USB_VENDORS,
)

SYS = Path("/sys")
DEV = Path("/dev")
HOST_CONF = ADOS_ETC_DIR / "host.conf"
FLEET_JSON = Path("/var/lib/ados/fleet.json")
INVITE_JSON = Path("/var/lib/ados/fleet-invite.json")
#: How the hotspot's addresses start; a drone at any other joined over the router.
HOTSPOT_PREFIX = "192.168.4."
MEDIA_KEY = ADOS_RUN_DIR / "mediamtx-api.key"
MEDIA_PATHS_URL = "http://127.0.0.1:9997/v3/paths/list?itemsPerPage=1000"

_HAILO_PCI_VENDOR = "0x1e60"
_TIMEOUT_S = 10.0
#: The admin directories a normal user's PATH leaves out.
_PATH = os.pathsep.join((os.environ.get("PATH", ""), "/usr/sbin", "/sbin", "/usr/bin", "/bin"))
_TOOLS = ("hostapd", "dnsmasq", "iw")


def _read(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None


def _run(*argv: str) -> str | None:
    """What a tool printed, or ``None`` when it is missing or failed."""
    program = shutil.which(argv[0], path=_PATH)
    if program is None:
        return None
    try:
        done = subprocess.run(  # noqa: S603
            [program, *argv[1:]],
            capture_output=True,
            text=True,
            errors="replace",
            timeout=_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return done.stdout + done.stderr if done.returncode == 0 else None


# --- WiFi adapters --------------------------------------------------------------


def parse_ap_support(phy_info: str | None) -> bool | None:
    """Whether ``iw phy <phy> info`` lists access point mode."""
    if phy_info is None:
        return None
    _, found, rest = phy_info.partition("Supported interface modes:")
    if not found:
        return None
    modes = []
    for line in rest.splitlines()[1:]:
        if not line.strip().startswith("* "):
            break
        modes.append(line.strip()[2:])
    return "AP" in modes


def parse_modes(iw_dev: str | None) -> dict[str, str]:
    """The mode of every interface in ``iw dev``."""
    modes: dict[str, str] = {}
    iface = None
    for line in (iw_dev or "").splitlines():
        words = line.split()
        if len(words) == 2 and words[0] == "Interface":
            iface = words[1]
        elif len(words) >= 2 and words[0] == "type" and iface:
            modes[iface] = words[1]
    return modes


def _usb_device(node: Path) -> Path | None:
    """The USB device a network interface hangs off, or ``None``."""
    try:
        start = (node / "device").resolve(strict=True)
    except OSError:
        return None
    for folder in (start, *list(start.parents)[:4]):
        if (folder / "idVendor").is_file():
            return folder
    return None


def _number(text: str | None, base: int = 10) -> int | None:
    try:
        return int(text or "", base)
    except ValueError:
        return None


def is_long_range(driver: str, vendor: int | None, product: int | None) -> bool:
    """Whether an adapter is a long-range radio, by the rule the radio service
    picks its adapters with."""
    name = driver.lower()
    if name.startswith(WFB_DENY_DRIVER_PREFIXES) or vendor in WFB_DENY_USB_VENDORS:
        return False
    if vendor is not None and product is not None and (vendor, product) in WFB_COMPATIBLE:
        return True
    return name in WFB_COMPATIBLE_DRIVERS


def wifi_adapters() -> tuple[WifiAdapter, ...]:
    modes = parse_modes(_run("iw", "dev"))
    found = []
    net = SYS / "class/net"
    for node in sorted(net.iterdir()) if net.is_dir() else []:
        phy = _read(node / "phy80211/name")
        if phy is None:
            continue
        link = node / "device/driver"
        driver = link.resolve().name if link.exists() else ""
        usb = _usb_device(node)
        speed = _read(usb / "speed") if usb else None
        found.append(
            WifiAdapter(
                iface=node.name,
                driver=driver,
                usb=usb is not None,
                usb_mbps=float(speed) if speed and re.fullmatch(r"\d+(\.\d+)?", speed) else None,
                ap_capable=parse_ap_support(_run("iw", "phy", phy, "info")),
                mode=modes.get(node.name),
                long_range=is_long_range(
                    driver,
                    _number(_read(usb / "idVendor"), 16) if usb else None,
                    _number(_read(usb / "idProduct"), 16) if usb else None,
                ),
            )
        )
    return tuple(found)


# --- saved configuration ----------------------------------------------------------


def parse_host(host_conf: str | None) -> tuple[bool, bool]:
    """Whether this is a personal computer, and whether it may run a hotspot. A
    dedicated box always may, a personal computer only when the install asked
    for one. No file means a dedicated box."""
    kind, hotspot = None, False
    for raw in (host_conf or "").splitlines():
        line = raw.strip()
        if kind is None and line.startswith(("host:", "host=")):
            kind = line[5:].strip().strip("\"'") or None
        elif line.startswith("hotspot:"):
            hotspot = line[8:].strip() == "true"
    personal = kind == "personal"
    return personal, hotspot or not personal


def _section(config: Any, *keys: str) -> dict[str, Any]:
    for key in keys:
        config = config.get(key) if isinstance(config, dict) else None
    return config if isinstance(config, dict) else {}


def _country(config: dict[str, Any]) -> str | None:
    regulatory = _section(config, "network", "regulatory")
    region = str(regulatory.get("region") or "").strip().upper()
    pinned = str(regulatory.get("mode") or "").strip().lower() == "region"
    return region if pinned and re.fullmatch(r"[A-Z]{2}", region) else None


def _is_hotspot_addr(addr: Any) -> bool:
    return addr is None or str(addr).startswith(HOTSPOT_PREFIX)


def _router_invited() -> bool:
    """Whether the last join file names an address on the router."""
    try:
        invite = json.loads(_read(INVITE_JSON) or "")
    except ValueError:
        return False
    return isinstance(invite, dict) and not _is_hotspot_addr(invite.get("gs_addr"))


def _saved_drones() -> int | None:
    """How many registered drones did not join over the router."""
    text = _read(FLEET_JSON)
    if text is None:
        return None if FLEET_JSON.exists() else 0
    try:
        slots = json.loads(text)
    except ValueError:
        return None
    if not isinstance(slots, dict):
        return None
    return sum(_is_hotspot_addr(_section(s, "lan").get("addr")) for s in slots.values())


def _paired() -> bool | None:
    """Whether this node is paired; ``None`` when its record cannot be made out."""
    text = _read(PAIRING_JSON)
    if text is None:
        return None if PAIRING_JSON.exists() else False
    try:
        record = json.loads(text)
    except ValueError:
        return None
    return record.get("paired") is True if isinstance(record, dict) else None


# --- running services --------------------------------------------------------------


def _agent_answers() -> bool:
    try:
        return _agent_http.call("GET", "/api/pairing/info", timeout=_TIMEOUT_S).ok
    except click.ClickException:
        return False


def _agent_view(path: str) -> dict[str, Any] | None:
    try:
        status, body = _agent_http.request("GET", path, check=False)
    except click.ClickException:
        return None
    return body if 200 <= status < 300 else None


def expected_paths(members: list[dict[str, Any]]) -> frozenset[str]:
    """The streams the ground station keeps for each drone on WiFi."""
    tags = [slot_tag(m) for m in members if m.get("bearer") == "wifi"]
    return frozenset(f"{tag}-{kind}" for tag in tags for kind in ("grid", "main"))


def media_paths() -> frozenset[str] | None:
    """The names of the media server's streams, or ``None`` when it is down."""
    key = _read(MEDIA_KEY)
    if not key:
        return None
    try:
        answer = httpx.get(MEDIA_PATHS_URL, auth=("ados", key), timeout=_TIMEOUT_S)
        body = answer.json() if answer.status_code == 200 else None
    except (httpx.HTTPError, ValueError):
        return None
    if not isinstance(body, dict):
        return None
    return frozenset(str(item.get("name")) for item in rows(body, "items"))


# --- drone hardware ---------------------------------------------------------------


def parse_ribbon_cameras(listing: str | None) -> list[str]:
    """The sensors in ``rpicam-hello --list-cameras``, one ``0 : imx708 [...]``
    line each."""
    return re.findall(r"^\s*\d+\s*:\s*(\S+)", listing or "", re.MULTILINE)


def cameras(config: dict[str, Any]) -> tuple[str, ...] | None:
    listing = _run("rpicam-hello", "--list-cameras")
    found = [f"ribbon camera {name}" for name in parse_ribbon_cameras(listing)]
    usb = set()
    video = SYS / "class/video4linux"
    for node in sorted(video.iterdir()) if video.is_dir() else []:
        driver = node / "device/driver"
        # One USB camera has several nodes; its interface folder is one.
        if driver.exists() and driver.resolve().name == "uvcvideo":
            usb.add(((node / "device").resolve(), _read(node / "name") or "camera"))
    found += [f"USB camera {name}" for _, name in sorted(usb)]
    configured = config.get("cameras")
    sources = [c.get("source") for c in configured if isinstance(c, dict)] if isinstance(
        configured, list
    ) else []
    sources.append(_section(config, "video", "camera").get("source"))
    if any("://" in str(s) for s in sources):
        found.append("a network camera in the configuration")
    # Without the listing tool a ribbon camera could be there unseen.
    return tuple(found) if found or listing is not None else None


def _hat_on_bus() -> bool:
    devices = SYS / "bus/pci/devices"
    return devices.is_dir() and any(
        _read(d / "vendor") == _HAILO_PCI_VENDOR for d in devices.iterdir()
    )


# --- everything together ------------------------------------------------------------


def require_access() -> None:
    """Refuse to run where root-only files would read as missing."""
    for path in (CONFIG_YAML, MEDIA_KEY, FLEET_JSON, INVITE_JSON):
        try:
            hidden = path.exists() and not os.access(path, os.R_OK)
        except PermissionError:
            hidden = True
        if hidden:
            raise click.ClickException("This needs to read protected files. Run: sudo ados doctor")


def collect() -> Facts:
    config = read_config_mapping(CONFIG_YAML)
    saved = canonical_profile(str(_section(config, "agent").get("profile") or ""))
    profile = normalize_profile(saved or _read_profile_conf_value())
    running = _agent_answers()
    if profile == "drone":
        return Facts(
            profile=profile,
            agent_running=running,
            hat_on_bus=_hat_on_bus(),
            hat_ready=(DEV / "hailo0").exists(),
            vision_backend=str(_section(config, "vision").get("backend") or "auto"),
            cameras=cameras(config),
        )
    if profile != "ground-station":
        return Facts(profile=profile, agent_running=running)

    hotspot = _section(config, "network", "hotspot")
    router_enabled = _section(config, "network", "fleet_router").get("enabled") is True
    router, router_error = None, None
    if running and router_enabled:
        try:
            router = station_call("GET", f"{GROUND_STATION}/network/fleet-router")
        except click.ClickException as exc:
            router_error = exc.format_message()
    personal, hotspot_allowed = parse_host(_read(HOST_CONF))
    fleet = _agent_view(f"{FLEET}/members") if running else None
    members = rows(fleet, "members") if fleet is not None else None
    if members is None:
        registered = _saved_drones()
    else:
        registered = sum(1 for m in members if not m.get("via_router"))
    return Facts(
        profile=profile,
        agent_running=running,
        hotspot_allowed=hotspot_allowed,
        hotspot_enabled=hotspot.get("enabled") is True,
        configured_radios=tuple(
            int(r.get("max_stations") or DEFAULT_STATIONS) for r in rows(hotspot, "radios")
        ),
        country=_country(config),
        missing_tools=tuple(t for t in _TOOLS if shutil.which(t, path=_PATH) is None),
        adapters=wifi_adapters(),
        hotspots=tuple(rows(fleet, "hotspots")) if fleet is not None else None,
        registered_drones=registered,
        expected_paths=expected_paths(members) if members is not None else None,
        media_paths=media_paths(),
        router_enabled=router_enabled,
        router=router,
        router_error=router_error,
        router_invited=_router_invited(),
        paired=_paired(),
        personal=personal,
        share_on_lan=_section(config, "host").get("share_on_lan") is True,
    )
