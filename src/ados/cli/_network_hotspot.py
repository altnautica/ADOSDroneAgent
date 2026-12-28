"""``ados network hotspot``: the WiFi network the drones join.

A ground station runs one hotspot on each WiFi dongle, all under the same name
and passphrase. The settings go through the network route Mission Control uses;
the country is the node's operating region, which the long-range radio shares.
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

_AP_PATH = f"{GROUND_STATION}/network/ap"

#: Applying settings restarts the hotspots and waits for each to come up.
_APPLY_TIMEOUT_S = 90.0

#: The settings of one radio; the rest of a radio's row is its live state.
_RADIO_KEYS = ("id", "match", "channel", "width_mhz", "standard", "max_stations")


def _read_ap() -> dict[str, Any]:
    ap = station_call("GET", f"{GROUND_STATION}/network").get("ap")
    if not isinstance(ap, dict):
        raise click.ClickException("The agent did not report the hotspot. Try again.")
    return ap


def _write_ap(update: dict[str, Any]) -> dict[str, Any]:
    return station_call("PUT", _AP_PATH, json_body=update, timeout=_APPLY_TIMEOUT_S)


def _on_air(ap: dict[str, Any]) -> bool:
    """Every radio is up, and there is at least one."""
    radios = rows(ap, "radios")
    return bool(radios) and all(r.get("up") for r in radios)


def _client_count(radio: dict[str, Any]) -> str:
    clients = radio.get("clients")
    used = str(len(clients)) if isinstance(clients, list) else "-"
    return f"{used} of {radio.get('max_stations')}"


def _print_ap(ap: dict[str, Any]) -> None:
    switch = "on" if ap.get("enabled") else "off"
    click.echo(f"Hotspot \"{plain(ap.get('ssid') or '-')}\" is switched {switch}.")
    radios = rows(ap, "radios")
    if radios:
        print_table(
            ("RADIO", "STATE", "CHANNEL", "WIDTH", "STANDARD", "DRONES", "INTERFACE"),
            [
                (
                    plain(r.get("id")),
                    "running" if r.get("up") else "stopped",
                    str(r.get("channel")),
                    f"{r.get('width_mhz')} MHz",
                    plain(r.get("standard")),
                    _client_count(r),
                    plain(r.get("iface") or "-"),
                )
                for r in radios
            ],
        )
    for notice in [ap.get("pending"), *(ap.get("warnings") or [])]:
        if notice:
            click.echo(plain(notice))
    if not ap.get("enabled"):
        click.echo("Switch it on with: sudo ados network hotspot on")
        return
    for r in radios:
        if not r.get("up") and r.get("error"):
            click.echo(f"Radio {plain(r.get('id'))}: {plain(r.get('error'))}")
    if not _on_air(ap):
        click.echo("Find out why with: sudo ados doctor")


def _finish(ap: dict[str, Any], as_json: bool) -> None:
    """Show the hotspot; exit 3 when it should be on and is not fully up."""
    if as_json:
        echo_json(ap)
    else:
        _print_ap(ap)
    if ap.get("enabled") and not _on_air(ap):
        degraded()


@click.group("hotspot", help="The WiFi network the drones join (ground station).")
def hotspot_group() -> None:
    pass


@hotspot_group.command("status")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def hotspot_status(as_json: bool) -> None:
    """Show the hotspot and each of its radios.

    Exits 3 when it is switched on but a radio is not running.
    """
    _finish(_read_ap(), as_json)


@hotspot_group.command("on", help="Switch the hotspot on, now and at every start.")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def hotspot_on(as_json: bool) -> None:
    _finish(_write_ap({"enabled": True}), as_json)


@hotspot_group.command("off", help="Switch the hotspot off; its drones lose this link.")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def hotspot_off(as_json: bool) -> None:
    _finish(_write_ap({"enabled": False}), as_json)


def read_passphrase(path: Path) -> str:
    """The passphrase in ``path``, without its line end."""
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise click.UsageError(f"Could not read the passphrase from {path}.") from exc
    passphrase = text.strip("\r\n")
    if not 8 <= len(passphrase) <= 63:
        raise click.UsageError(f"The passphrase in {path} must have 8 to 63 characters.")
    return passphrase


def _with_radio(
    ap: dict[str, Any], radio_id: str | None, change: dict[str, Any]
) -> list[dict[str, Any]]:
    """The full radio list with ``change`` made to one radio."""
    radios = [{k: r.get(k) for k in _RADIO_KEYS} for r in rows(ap, "radios")]
    ids = [str(r["id"]) for r in radios]
    if not ids:
        raise click.ClickException(
            "This ground station has no hotspot radio to set. Check the WiFi "
            "dongles with: sudo ados doctor"
        )
    if radio_id is None:
        if len(ids) > 1:
            raise click.UsageError(f"Say which radio with --radio ({' or '.join(ids)}).")
        radio_id = ids[0]
    if radio_id not in ids:
        raise click.UsageError(f"There is no radio '{radio_id}'. Use {' or '.join(ids)}.")
    return [{**r, **change} if str(r["id"]) == radio_id else r for r in radios]


@hotspot_group.command("set")
@click.option("--ssid", help="Network name; starts with ADOS-GS-.")
@click.option(
    "--pass-file",
    type=click.Path(exists=True, dir_okay=False, path_type=Path),
    help="File holding the passphrase (8 to 63 characters).",
)
@click.option("--country", help="Two-letter country code, such as IN or DE.")
@click.option("--radio", "radio_id", help="The radio the options below apply to.")
@click.option("--channel", type=int, help="WiFi channel: 1-13, 36-48 or 149-165.")
@click.option("--width", type=click.Choice(["20", "40", "80"]), help="Channel width in MHz.")
@click.option("--standard", type=click.Choice(["n", "ac", "ax"]), help="WiFi 4, 5 or 6.")
@click.option("--max-stations", type=click.IntRange(min=1), help="Most drones on this radio.")
@click.option(
    "--auto",
    is_flag=True,
    help="Forget the per-radio settings and let the ground station choose them.",
)
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def hotspot_set(
    ssid: str | None,
    pass_file: Path | None,
    country: str | None,
    radio_id: str | None,
    channel: int | None,
    width: str | None,
    standard: str | None,
    max_stations: int | None,
    auto: bool,
    as_json: bool,
) -> None:
    """Change the hotspot's settings.

    The hotspot restarts, so connected drones drop off for a few seconds. After
    a new name or passphrase, drones need a new join file. The country also
    applies to the long-range radio.

    Changing one radio fixes the settings of all of them; --auto undoes that. It
    cannot be combined with --radio, --channel, --width, --standard or
    --max-stations.
    """
    change: dict[str, Any] = {
        "channel": channel,
        "width_mhz": int(width) if width else None,
        "standard": standard,
        "max_stations": max_stations,
    }
    change = {k: v for k, v in change.items() if v is not None}
    if auto and (change or radio_id is not None):
        raise click.UsageError(
            "--auto cannot be combined with --radio, --channel, --width, "
            "--standard or --max-stations."
        )
    if radio_id is not None and not change:
        raise click.UsageError(
            "--radio needs --channel, --width, --standard or --max-stations."
        )
    region = country.strip().upper() if country is not None else None
    if region is not None and not (len(region) == 2 and region.isascii() and region.isalpha()):
        raise click.UsageError(f"'{country}' is not a two-letter country code, such as IN.")

    update: dict[str, Any] = {}
    if ssid is not None:
        if not ssid:
            raise click.UsageError("The network name is empty.")
        update["ssid"] = ssid
    if pass_file is not None:
        update["passphrase"] = read_passphrase(pass_file)
    if auto:
        update["radios"] = []
    if not (update or change or region):
        raise click.UsageError("Nothing to change. See: ados network hotspot set --help")

    # Read first: it refuses a node that is not a ground station before the
    # country, which any node accepts, is written.
    ap = _read_ap()
    if change:
        update["radios"] = _with_radio(ap, radio_id, change)
    if region is not None:
        station_call(
            "PUT",
            "/api/config",
            json_body={
                "changes": [
                    {"key": "network.regulatory.mode", "value": "region"},
                    {"key": "network.regulatory.region", "value": region},
                ]
            },
            timeout=_APPLY_TIMEOUT_S,
        )
    ap = _write_ap(update) if update else _read_ap()
    if auto and not as_json:
        click.echo(
            "Automatic: every WiFi dongle that can host a hotspot runs one, on a "
            "channel the ground station picks."
        )
    _finish(ap, as_json)


@hotspot_group.command("clients")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def hotspot_clients(as_json: bool) -> None:
    """List the devices connected to the hotspot.

    Exits 3 when a radio could not be asked.
    """
    ap = _read_ap()
    radios = rows(ap, "radios")
    unread = [str(r.get("id")) for r in radios if r.get("up") and r.get("clients") is None]
    clients = [
        {"radio": r.get("id"), "mac": mac} for r in radios for mac in (r.get("clients") or [])
    ]
    if as_json:
        echo_json({"clients": clients, "unread_radios": unread})
    else:
        if clients:
            print_table(
                ("RADIO", "DEVICE"), [(plain(c["radio"]), plain(c["mac"])) for c in clients]
            )
        elif not unread:
            click.echo("Nothing is connected to the hotspot.")
        for radio in unread:
            click.echo(f"Radio {plain(radio)} did not say who is connected. Try again.")
    if unread:
        degraded()


__all__ = ["hotspot_group", "read_passphrase"]
