"""``ados network router``: the operator's own WiFi router, which the drones can
join instead of, or beside, the hotspot.

The router runs itself. The ground station is on it by cable and only has to know
its WiFi name and passphrase, which go into the drones' join file.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any

import click

from ados.cli._fleet_api import (
    GROUND_STATION,
    degraded,
    echo_json,
    plain,
    print_table,
    rows,
    station_call,
)
from ados.cli._network_hotspot import read_passphrase

_ROUTER_PATH = f"{GROUND_STATION}/network/fleet-router"


def _print_ports(router: dict[str, Any]) -> None:
    print_table(
        ("PORT", "MAC", "ADDRESS"),
        [
            (plain(p.get("name")), plain(p.get("mac")), plain(p.get("addr") or "-"))
            for p in rows(router, "ports")
        ],
    )


def _print_router(router: dict[str, Any]) -> None:
    enabled = router.get("enabled")
    switch = "on" if enabled else "off"
    click.echo(f'Fleet router "{plain(router.get("ssid") or "-")}" is switched {switch}.')
    if router.get("addr"):
        click.echo(f"Address: {plain(router.get('addr'))}. Reserve this address in the router.")
    chosen = router.get("interface")
    if router.get("iface") or chosen:
        how = f"chosen by its MAC address {plain(chosen)}" if chosen else "found automatically"
        click.echo(f"Port: {plain(router.get('iface') or '-')}, {how}")
    if not router.get("passphrase_set"):
        click.echo("No passphrase is saved.")
    for notice in [router.get("problem"), *(router.get("warnings") or [])]:
        if notice:
            click.echo(plain(notice))
    if not enabled:
        known = router.get("ssid") and router.get("passphrase_set")
        needed = "" if known else " --ssid NAME --pass-file FILE"
        click.echo(f"Switch it on with: sudo ados network router set{needed}")
    elif router.get("problem") and not router.get("addr") and len(rows(router, "ports")) > 1:
        _print_ports(router)
        click.echo("Choose the port with: sudo ados network router set --port MAC")


def _finish(router: dict[str, Any], as_json: bool) -> None:
    """Show the router; exit 3 when it is on and drones cannot use it."""
    if as_json:
        echo_json(router)
    else:
        _print_router(router)
    if router.get("enabled") and router.get("problem"):
        degraded()


@click.group("router", help="Your own WiFi router for the drones (ground station).")
def router_group() -> None:
    pass


@router_group.command("show")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def router_show(as_json: bool) -> None:
    """Show the router and this ground station's address on it.

    Exits 3 when it is switched on but drones cannot use it.
    """
    _finish(station_call("GET", _ROUTER_PATH), as_json)


@router_group.command("set")
@click.option("--ssid", help="The router's WiFi name.")
@click.option(
    "--pass-file",
    type=click.Path(exists=True, dir_okay=False, path_type=Path),
    help="File holding the router's WiFi passphrase (8 to 63 characters).",
)
@click.option(
    "--port",
    metavar="MAC",
    help="MAC address of the wired port the router is on; '' finds it automatically.",
)
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def router_set(ssid: str | None, pass_file: Path | None, port: str | None, as_json: bool) -> None:
    """Switch the router on, with these settings.

    What is left out stays as it was saved. After a new name or passphrase,
    drones need a new join file. A personal computer is also opened to the
    network, because drones could not register with it otherwise.

    Exits 3 when the settings are saved but drones cannot use the router yet.
    """
    update: dict[str, Any] = {"enabled": True}
    if ssid is not None:
        if not ssid:
            raise click.UsageError("The network name is empty.")
        update["ssid"] = ssid
    if pass_file is not None:
        update["passphrase"] = read_passphrase(pass_file)
    if port is not None:
        update["interface"] = port
    # The answer is shown as it is, without another read: the agent may restart
    # right after it.
    _finish(station_call("PUT", _ROUTER_PATH, json_body=update), as_json)


@router_group.command("off")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def router_off(as_json: bool) -> None:
    """Switch the router off. Its settings stay saved."""
    _finish(station_call("PUT", _ROUTER_PATH, json_body={"enabled": False}), as_json)


__all__ = ["router_group"]
