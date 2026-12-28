"""The checks behind ``ados doctor``: what was found on the node in, verdicts out.

Nothing here touches the machine; :mod:`ados.cli._doctor_probe` collects the
:class:`Facts`. A fact that could not be read is ``None``, and its check is
skipped rather than guessed.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Literal

State = Literal["ok", "warn", "fail", "skip"]

#: How many hotspots the agent runs when no radio is configured by hand.
AUTO_HOTSPOTS = 2
#: How many drones one hotspot takes when the configuration does not say.
DEFAULT_STATIONS = 13
#: The slowest USB link that carries a hotspot or a long-range radio.
MIN_USB_MBPS = 480.0
#: Faults the station also reports as the router's ``problem``, in the same
#: words. Each has a check of its own, so the router check leaves them to it.
NOT_PAIRED = (
    "Pair this ground station first. Anyone on the router's network could take it over otherwise."
)
NOT_SHARED = "This computer answers only itself, so no drone can register."
#: How to pair a station that refuses the claim from the router's network.
PAIR_BESIDE_ROUTER = (
    "Open http://localhost:8080 on this computer, or pair over its Tailscale address."
)

_INSTALL = (
    "curl -sSL https://raw.githubusercontent.com/altnautica/ADOSDroneAgent"
    "/main/scripts/install.sh | sudo bash -s --"
)


@dataclass(frozen=True)
class Check:
    """One verdict. ``fix`` is one instruction, set exactly when it is needed."""

    id: str
    title: str
    state: State
    detail: str
    fix: str | None = None


@dataclass(frozen=True)
class WifiAdapter:
    """One wireless interface."""

    iface: str
    driver: str
    #: Plugged into USB, as opposed to built into the board.
    usb: bool
    #: The speed USB negotiated, in Mbps.
    usb_mbps: float | None
    #: Whether it can host a hotspot.
    ap_capable: bool | None
    #: What it does now: ``AP``, ``managed``, ``monitor``.
    mode: str | None
    #: A long-range radio, which never hosts a hotspot.
    long_range: bool = False


@dataclass(frozen=True)
class Facts:
    """What the probes found."""

    profile: str
    agent_running: bool
    # Ground station.
    hotspot_allowed: bool = True
    hotspot_enabled: bool = False
    #: ``max_stations`` of each radio in the configuration; empty means automatic.
    configured_radios: tuple[int, ...] = ()
    country: str | None = None
    missing_tools: tuple[str, ...] = ()
    adapters: tuple[WifiAdapter, ...] = ()
    #: The hotspots as the running agent reports them.
    hotspots: tuple[dict[str, Any], ...] | None = None
    #: Without those on the fleet router, which take no room on a hotspot.
    registered_drones: int | None = None
    #: The video paths the fleet should have, from the drones on WiFi.
    expected_paths: frozenset[str] | None = None
    #: The video paths the media server has; ``None`` when it does not answer.
    media_paths: frozenset[str] | None = None
    router_enabled: bool = False
    #: The fleet router as the running agent reports it.
    router: dict[str, Any] | None = None
    #: Why the running agent did not report it.
    router_error: str | None = None
    #: Whether the last join file was made for the router.
    router_invited: bool = False
    paired: bool | None = None
    #: Somebody's own computer, which answers only itself unless it is shared.
    personal: bool = False
    share_on_lan: bool = False
    # Drone.
    hat_on_bus: bool = False
    hat_ready: bool = False
    vision_backend: str = "auto"
    cameras: tuple[str, ...] | None = None


def _plural(count: int, noun: str) -> str:
    return f"{count} {noun}" if count == 1 else f"{count} {noun}s"


def _dongles(facts: Facts) -> list[WifiAdapter]:
    """The adapters a hotspot belongs on: the USB ones that can host one, else
    whatever the board has built in that can."""
    able = [a for a in facts.adapters if a.ap_capable and not a.long_range]
    return [a for a in able if a.usb] or able


def _expected_hotspots(facts: Facts) -> int:
    wanted = len(facts.configured_radios) or AUTO_HOTSPOTS
    return min(wanted, len(_dongles(facts)))


def _router_only(facts: Facts) -> bool:
    return facts.router_enabled and not facts.hotspot_enabled


def check_agent(facts: Facts) -> Check:
    title = "Agent"
    if facts.agent_running:
        return Check("agent", title, "ok", "The agent is running.")
    return Check(
        "agent",
        title,
        "fail",
        "The agent is not running, so some checks are skipped.",
        "Start it: sudo systemctl start ados-supervisor",
    )


def check_router(facts: Facts) -> Check:
    title = "Fleet router"
    router = facts.router
    if facts.router_error:
        fix = "Find out why with: ados logs"
        return Check("router", title, "fail", f"Could not read it: {facts.router_error}", fix)
    if router is None:
        return Check("router", title, "skip", "The agent looks for it.")
    problem = router.get("problem")
    if str(problem).startswith(NOT_SHARED):
        detail = "It is looked for once this computer is open to the network."
        return Check("router", title, "skip", detail)
    if not problem:
        where = f"{router.get('addr')} on port {router.get('iface')}"
        return Check("router", title, "ok", f"This computer is {where}.")
    addressed = [p for p in router.get("ports") or () if p.get("addr")]
    if not (router.get("ssid") and router.get("passphrase_set")):
        fix = "Set it up: sudo ados network router set --ssid NAME --pass-file FILE"
    elif not router.get("interface") and len(addressed) > 1:
        macs = " or ".join(str(p.get("mac")) for p in addressed)
        fix = f"Choose it by its MAC address ({macs}): sudo ados network router set --port MAC"
    else:
        fix = "Correct that, then run: sudo ados doctor"
    return Check("router", title, "fail", str(problem), fix)


def check_router_address(facts: Facts) -> Check:
    title = "Address on the router"
    if facts.router is None or not facts.router.get("addr"):
        return Check("router_address", title, "skip", "There is no address to compare.")
    warnings = facts.router.get("warnings")
    if warnings:
        return Check(
            "router_address",
            title,
            "warn",
            " ".join(str(w) for w in warnings),
            "Reserve the old address in the router, then run: sudo ados doctor",
        )
    if not facts.router_invited:
        detail = "No join file was made for the router yet."
        return Check("router_address", title, "skip", detail)
    return Check("router_address", title, "ok", "It did not change since the last join file.")


def check_paired(facts: Facts) -> Check:
    title = "Ground station paired"
    if facts.paired is None:
        return Check("paired", title, "skip", "Could not read whether it is paired.")
    if facts.paired:
        return Check("paired", title, "ok", "It is paired.")
    return Check("paired", title, "fail", NOT_PAIRED, PAIR_BESIDE_ROUTER)


def check_share_on_lan(facts: Facts) -> Check:
    title = "Open to the network"
    if not facts.personal:
        return Check("share_on_lan", title, "skip", "Only a personal computer has to be opened.")
    if facts.share_on_lan:
        return Check("share_on_lan", title, "ok", "Drones on the router can reach this computer.")
    fix = "Open it: sudo ados network router set"
    return Check("share_on_lan", title, "fail", NOT_SHARED, fix)


def check_hotspot_allowed(facts: Facts) -> Check:
    title = "Hotspot allowed"
    if facts.hotspot_allowed:
        return Check("hotspot_allowed", title, "ok", "This computer may run a hotspot.")
    return Check(
        "hotspot_allowed",
        title,
        "fail",
        "The agent was installed on a personal computer without a hotspot.",
        f"Install again with the hotspot: {_INSTALL} --upgrade --hotspot",
    )


def check_tools(facts: Facts) -> Check:
    title = "Hotspot programs"
    if not facts.missing_tools:
        return Check("tools", title, "ok", "hostapd, dnsmasq and iw are installed.")
    missing = " ".join(facts.missing_tools)
    return Check(
        "tools",
        title,
        "fail",
        f"Missing: {', '.join(facts.missing_tools)}.",
        f"Install what is missing: sudo apt install -y {missing}",
    )


def check_country(facts: Facts) -> Check:
    title = "Country"
    if facts.country:
        return Check("country", title, "ok", f"Set to {facts.country}.")
    return Check(
        "country",
        title,
        "fail",
        "No country is set, so the WiFi may use channels that are not allowed here.",
        "Set yours, for example India: sudo ados network regulatory region IN",
    )


def check_dongles(facts: Facts) -> Check:
    title = "WiFi dongles"
    candidates = [a for a in facts.adapters if not a.long_range]
    able = _dongles(facts)
    if able:
        names = ", ".join(a.iface for a in able)
        return Check(
            "dongles", title, "ok", f"{_plural(len(able), 'adapter')} can host a hotspot: {names}."
        )
    unknown = [a for a in candidates if a.ap_capable is None]
    if unknown:
        return Check("dongles", title, "skip", "Could not ask what the WiFi adapters can do.")
    if candidates:
        names = ", ".join(a.iface for a in candidates)
        return Check(
            "dongles",
            title,
            "fail",
            f"The WiFi here ({names}) cannot host a hotspot.",
            "Plug in a USB WiFi dongle that supports access point mode, then run: sudo ados doctor",
        )
    return Check(
        "dongles",
        title,
        "fail",
        "No WiFi dongle was found.",
        "Plug a USB WiFi dongle into a USB 3 port, then run: sudo ados doctor",
    )


def check_usb_speed(facts: Facts) -> Check:
    title = "USB speed"
    on_usb = [a for a in facts.adapters if a.usb]
    if _router_only(facts):
        # The dongles are not used then; the long-range radio still is.
        on_usb = [a for a in on_usb if a.long_range]
        if not on_usb:
            return Check("usb_speed", title, "skip", "Drones use the router.")
    slow = [a for a in on_usb if a.usb_mbps is not None and a.usb_mbps < MIN_USB_MBPS]
    if slow:
        names = ", ".join(f"{a.iface} ({a.usb_mbps:g} Mbps)" for a in slow)
        return Check(
            "usb_speed",
            title,
            "warn",
            f"Too slow for video: {names}.",
            "Move it to a USB 3 port or use a shorter cable, then run: sudo ados doctor",
        )
    if not on_usb:
        return Check("usb_speed", title, "skip", "No WiFi adapter is on USB.")
    if any(a.usb_mbps is None for a in on_usb):
        return Check("usb_speed", title, "skip", "Could not read the USB speed.")
    names = ", ".join(a.iface for a in on_usb)
    return Check("usb_speed", title, "ok", f"480 Mbps or more: {names}.")


def check_hotspots(facts: Facts) -> Check:
    title = "Hotspots"
    if not facts.hotspot_enabled:
        return Check(
            "hotspots",
            title,
            "fail",
            "The hotspot is switched off.",
            "Switch it on: sudo ados network hotspot on",
        )
    expected = _expected_hotspots(facts)
    restart = "Restart it: sudo ados network hotspot on"
    if facts.hotspots is not None:
        down = [h for h in facts.hotspots if not h.get("up")]
        if down:
            why = "; ".join(f"{h.get('id')}: {h.get('error') or 'not running'}" for h in down)
            state: State = "fail" if len(down) == len(facts.hotspots) else "warn"
            return Check("hotspots", title, state, f"Not running: {why}.", restart)
        running = len(facts.hotspots)
    else:
        running = sum(1 for a in facts.adapters if a.mode == "AP" and not a.long_range)
        if running < expected and not facts.agent_running:
            return Check("hotspots", title, "skip", "They start with the agent.")
    if expected == 0 and running == 0:
        return Check("hotspots", title, "skip", "There is no dongle to run one on.")
    if running < expected:
        return Check(
            "hotspots",
            title,
            "warn" if running else "fail",
            f"{_plural(running, 'hotspot')} running for {_plural(expected, 'dongle')}.",
            restart,
        )
    return Check("hotspots", title, "ok", f"{_plural(running, 'hotspot')} running.")


def check_capacity(facts: Facts) -> Check:
    title = "Room for the drones"
    if facts.registered_drones is None:
        return Check("capacity", title, "skip", "Could not read how many drones belong here.")
    # A dongle whose hotspot is not up yet counts: starting it is another
    # check's fix, and buying one more would be the wrong advice.
    limits = facts.configured_radios or (DEFAULT_STATIONS,) * AUTO_HOTSPOTS
    reported = [int(h.get("max_stations") or 0) for h in facts.hotspots or ()]
    room = sum(reported) + sum(limits[len(reported) : _expected_hotspots(facts)])
    if room == 0:
        return Check("capacity", title, "skip", "There is no hotspot to count.")
    drones = _plural(facts.registered_drones, "drone")
    if room < facts.registered_drones:
        return Check(
            "capacity",
            title,
            "warn",
            f"{drones} belong here, but the hotspots take {room}.",
            "Plug in one more WiFi dongle, then run: sudo ados network hotspot on",
        )
    return Check("capacity", title, "ok", f"{drones}, room for {room}.")


def check_media(facts: Facts) -> Check:
    title = "Video server"
    restart = "Restart it: sudo systemctl restart ados-mediamtx-gs"
    if facts.media_paths is None:
        if not facts.agent_running:
            return Check("video_server", title, "skip", "It starts with the agent.")
        return Check("video_server", title, "fail", "The video server does not answer.", restart)
    if facts.expected_paths is None:
        return Check(
            "video_server", title, "skip", "Running. Which drones to expect is not known."
        )
    missing = sorted(facts.expected_paths - facts.media_paths)
    if missing:
        return Check(
            "video_server",
            title,
            "fail",
            f"Running, but without these streams: {', '.join(missing)}.",
            restart,
        )
    return Check("video_server", title, "ok", "Running, with a stream for every drone on WiFi.")


def check_camera(facts: Facts) -> Check:
    title = "Camera"
    if facts.cameras is None:
        return Check("camera", title, "skip", "Could not look for cameras.")
    if facts.cameras:
        return Check("camera", title, "ok", f"Found {', '.join(facts.cameras)}.")
    return Check(
        "camera",
        title,
        "fail",
        "No camera was found.",
        "Reseat both ends of the camera cable with the power off, "
        "start the drone and run: sudo ados doctor",
    )


def check_hat(facts: Facts) -> Check:
    title = "AI HAT"
    if facts.hat_ready:
        return Check("ai_hat", title, "ok", "Found, and its driver is loaded.")
    if facts.hat_on_bus:
        return Check(
            "ai_hat",
            title,
            "fail",
            "Plugged in, but its driver is not loaded.",
            "Install the driver and restart: sudo ados update && sudo reboot",
        )
    if facts.vision_backend == "hailo":
        return Check(
            "ai_hat",
            title,
            "fail",
            "Object detection is set to use an AI HAT, but none was found.",
            "Reseat the HAT and its flat cable with the power off, "
            "start the drone and run: sudo ados doctor",
        )
    return Check("ai_hat", title, "skip", "None found; detection does not use one.")


_COMMON = (check_agent,)
_GROUND = (
    check_hotspot_allowed,
    check_tools,
    check_country,
    check_dongles,
    check_usb_speed,
    check_hotspots,
    check_capacity,
    check_media,
)
_ROUTER = (check_router, check_router_address, check_paired, check_share_on_lan)
#: The checks about what only a hotspot needs, by id.
_HOTSPOT_ONLY = frozenset({"hotspot_allowed", "tools", "dongles", "hotspots", "capacity"})
_DRONE = (check_camera, check_hat)


def run_checks(facts: Facts) -> list[Check]:
    """Every check that applies to this node's profile, in the order to fix them."""
    own = {"ground-station": _GROUND, "drone": _DRONE}.get(facts.profile, ())
    router = _ROUTER if facts.router_enabled else ()
    checks = [check(facts) for check in (*_COMMON, *router, *own)]
    if not _router_only(facts):
        return checks
    return [
        Check(c.id, c.title, "skip", "Drones use the router.") if c.id in _HOTSPOT_ONLY else c
        for c in checks
    ]


def verdict(checks: list[Check]) -> int:
    """The exit code: 1 when something is broken, 3 when something needs a
    look, else 0. A skipped check never changes it."""
    states = {c.state for c in checks}
    return 1 if "fail" in states else 3 if "warn" in states else 0
