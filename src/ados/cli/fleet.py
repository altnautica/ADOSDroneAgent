"""``ados fleet``: add drones to this ground station and look after them.

``ados fleet invite`` writes the join file. Copied to the boot partition of a
drone's SD card, it is all a drone needs: it joins the hotspot or the fleet
router and registers by itself on its next start.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from datetime import datetime
from pathlib import Path
from typing import Any
from urllib.parse import quote

import click

from ados.cli._fleet_api import (
    BEARER_WORDS,
    FLEET,
    StationRefusal,
    degraded,
    echo_json,
    find_drone,
    fleet_document,
    label,
    names_of,
    number,
    pick_drone,
    plain,
    print_table,
    rows,
    slot_tag,
    station_call,
)

JOIN_FILE_NAME = "ados-join.json"

#: What of a join file is shown: everything but the passphrase and the token.
_SUMMARY_KEYS = ("ssid", "country", "gs_device_id", "gs_addr", "expires_at", "max_uses")

#: The ground station asks up to 24 drones one after another, 8 s each.
_REBALANCE_TIMEOUT_S = 200.0


@click.group("fleet", help="Add drones to this ground station and manage them.")
def fleet_group() -> None:
    pass


def _can_ask(as_json: bool) -> bool:
    """Whether somebody is there to answer a question."""
    return not as_json and sys.stdin.isatty()


# --- invite -------------------------------------------------------------------


def _target(out: str | None) -> Path:
    path = Path(out) if out else Path(JOIN_FILE_NAME)
    return path / JOIN_FILE_NAME if path.is_dir() else path


def _write_private(path: Path, text: str) -> None:
    """Write ``text`` so that only the owner can read it and no half-written
    file is ever seen. A FAT memory stick keeps no permissions."""
    fd, tmp = tempfile.mkstemp(prefix=".ados-join-", dir=path.parent)  # mode 0600
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp, path)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise


def _when(unix_seconds: Any) -> str:
    if not isinstance(unix_seconds, (int, float)):
        return "an unknown time"
    return datetime.fromtimestamp(unix_seconds).astimezone().strftime("%Y-%m-%d %H:%M")


@fleet_group.command("invite")
@click.option("--out", default=None, help="Where to write the file; '-' prints it.")
@click.option(
    "--hours",
    type=click.IntRange(min=1),
    default=24,
    show_default=True,
    help="How long new drones can join with it.",
)
@click.option(
    "--max",
    "max_uses",
    type=click.IntRange(1, 24),
    default=24,
    show_default=True,
    help="How many new drones can join with it.",
)
@click.option(
    "--network",
    type=click.Choice(["hotspot", "router"]),
    help="The WiFi the drones join. Without it: the router when it is on, else the hotspot.",
)
@click.option("--force", is_flag=True, help="Replace the file if it exists.")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def invite(
    out: str | None,
    hours: int,
    max_uses: int,
    network: str | None,
    force: bool,
    as_json: bool,
) -> None:
    """Write a join file that lets drones join by themselves.

    The file holds the passphrase of the WiFi the drones join, so keep it
    private. Making a new one stops the previous one from adding more drones.
    """
    to_stdout = out == "-"
    path = _target(None if to_stdout else out)
    # Checked before the request, which already ends the previous invite.
    if not to_stdout:
        if not path.parent.is_dir():
            raise click.UsageError(f"There is no folder {path.parent}.")
        if path.exists() and not force:
            raise click.UsageError(f"{path} already exists. Add --force to replace it.")

    wanted: dict[str, Any] = {"hours": hours, "max_uses": max_uses}
    if network is not None:
        wanted["network"] = network
    join_file = station_call("POST", f"{FLEET}/invite", json_body=wanted)
    text = json.dumps(join_file, indent=2) + "\n"
    if to_stdout:
        click.echo(text, nl=False)
        return
    try:
        _write_private(path, text)
    except OSError as exc:
        raise click.ClickException(
            f"Could not write {path}: {exc.strerror or exc}. Choose another place with --out."
        ) from exc

    if as_json:
        echo_json({"path": str(path), **{k: join_file.get(k) for k in _SUMMARY_KEYS}})
        return
    ssid = plain(join_file.get("ssid"))
    click.echo(f"Join file written to {path}")
    click.echo(
        f"Up to {join_file.get('max_uses')} drones can join "
        f'"{ssid}" with it until {_when(join_file.get("expires_at"))}.'
    )
    click.echo(
        f"\nCopy it to the boot partition of each drone's SD card as {JOIN_FILE_NAME}\n"
        f"(on a running drone: /boot/firmware/{JOIN_FILE_NAME}), then start the drone.\n"
        f'It holds the passphrase of "{ssid}", so delete it when you are done.\n'
        "Watch the drones arrive with: ados fleet list"
    )


# --- list ---------------------------------------------------------------------


def _is_offline(member: dict[str, Any]) -> bool:
    return member.get("bearer") not in ("wifi", "rtl")


def _link(member: dict[str, Any]) -> str:
    word = BEARER_WORDS.get(str(member.get("bearer")), "offline")
    if member.get("bearer") == "wifi" and member.get("via_router"):
        return f"{word} router"
    where = None if _is_offline(member) else member.get("ap_id") or member.get("group")
    return f"{word} {plain(where)}" if where else word


def _armed(member: dict[str, Any]) -> str:
    return {True: "armed", False: "disarmed"}.get(member.get("armed"), "-")  # type: ignore[arg-type]


def _print_hotspots(document: dict[str, Any]) -> None:
    for spot in rows(document, "hotspots"):
        name = f"Hotspot {plain(spot.get('id'))}"
        if spot.get("up"):
            click.echo(
                f"{name}: channel {spot.get('channel')}, "
                f"{number(spot.get('stations'))} of {spot.get('max_stations')} drones, "
                f"busy {number(spot.get('busy_pct'), '%')}"
            )
        else:
            click.echo(f"{name}: not running. {plain(spot.get('error') or '')}".rstrip())


def _print_router(router: dict[str, Any]) -> None:
    name = f'Router "{plain(router.get("ssid") or "-")}"'
    if router.get("problem"):
        click.echo(f"{name}: {plain(router.get('problem'))}")
        return
    parts = [f"this station is {plain(router.get('addr') or '-')}"]
    for ap in rows(router, "aps"):
        noun = "drone" if ap.get("drones") == 1 else "drones"
        parts.append(f"{number(ap.get('drones'))} {noun} on access point {plain(ap.get('bssid'))}")
    click.echo(f"{name}: {', '.join(parts)}")


@fleet_group.command("list")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def list_drones(as_json: bool) -> None:
    """Show every drone and how it is connected.

    A * marks the selected drone (see `ados fleet select`).

    Exits 3 when a drone is offline, a hotspot is not running, the router cannot
    be used, or a removed drone has not confirmed.
    """
    document = fleet_document()
    members = rows(document, "members")
    reserved = rows(document, "reserved")
    router = document.get("router") or {}
    selected = document.get("selected")
    if as_json:
        echo_json(document)
    else:
        _print_hotspots(document)
        if router:
            _print_router(router)
        if members:
            print_table(
                ("DRONE", "NAME", "LINK", "SIGNAL", "SPEED", "VIDEO", "STATE", "DEVICE ID"),
                [
                    (
                        slot_tag(m) + (" *" if m.get("device_id") == selected else ""),
                        plain(m.get("name") or "-"),
                        _link(m),
                        number(m.get("signal_dbm"), " dBm"),
                        number(m.get("rx_mbps"), " Mbps"),
                        plain(m.get("tier") or "-"),
                        _armed(m),
                        plain(m.get("device_id")),
                    )
                    for m in members
                ],
            )
        else:
            click.echo("No drones yet. Add some with: ados fleet invite")
        for m in members:
            if m.get("device_id") == selected:
                click.echo(f"* {label(m)} is selected: this station's controls follow it.")
        for m in members:
            if m.get("system_id_conflict"):
                click.echo(
                    f"{label(m)} uses the same MAVLink system id as another drone. It is still "
                    "controlled on its own here; programs that address drones by id are refused."
                )
        for kept in reserved:
            click.echo(
                f"{label(kept)} was removed but has not confirmed, so its slot stays reserved. "
                f"{plain(kept.get('reason') or '')} "
                f"Free the slot with: ados fleet release {kept.get('slot')}"
            )
    down = [h for h in rows(document, "hotspots") if not h.get("up")]
    if down or router.get("problem") or reserved or any(_is_offline(m) for m in members):
        degraded()


# --- select ---------------------------------------------------------------------


def _select(device_id: Any, confirm: bool) -> dict[str, Any]:
    body = {"device_id": device_id, "confirm": confirm}
    return station_call("POST", f"{FLEET}/select", json_body=body)


@fleet_group.command("select")
@click.argument("drone", required=False)
@click.option("--none", "nobody", is_flag=True, help="Select no drone.")
@click.option("--force", is_flag=True, help="Select even while an armed drone is being flown.")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def select(drone: str | None, nobody: bool, force: bool, as_json: bool) -> None:
    """Choose the DRONE that this ground station's own controls follow.

    Its cockpit, plugged-in controller and screen are about the selected drone.
    DRONE is a slot (3 or d03), a name or a device id. A fleet of one drone
    always has that drone selected.

    While the controller is flying an armed drone, selecting another one stops
    it from flying the first. The command then asks, or needs --force when
    nobody can answer.
    """
    if nobody == (drone is not None):
        raise click.UsageError("Name one drone, or use --none.")
    members = rows(fleet_document(), "members")
    wanted = None if drone is None else pick_drone(members, drone).get("device_id")
    try:
        body = _select(wanted, force)
    except StationRefusal as exc:
        if exc.code != "E_STICKS_IN_USE":
            raise
        if not _can_ask(as_json):
            raise click.ClickException(f"{exc.message} To do it anyway, add --force.") from exc
        click.confirm(f"{exc.message} Do it anyway?", abort=True)
        body = _select(wanted, True)
    if as_json:
        echo_json(body)
        return
    now = body.get("device_id")
    if now is None:
        click.echo("No drone is selected.")
    elif nobody:
        click.echo(f"{names_of(members, [now])} stays selected: it is the only drone here.")
    else:
        click.echo(f"Selected {names_of(members, [now])}.")


# --- remove, release, rename, rebalance -----------------------------------------

# The station asks the drone over each of its links before it answers.
_REMOVE_TIMEOUT = 30.0

_AMONG_RESERVED = "No slot is reserved for '{}'. See them with: ados fleet list"


def _member_path(member: dict[str, Any]) -> str:
    return f"{FLEET}/members/{quote(str(member.get('device_id')), safe='')}"


@fleet_group.command("remove")
@click.argument("drone")
@click.option("--yes", is_flag=True, help="Do not ask.")
@click.option("--force", is_flag=True, help="Remove a drone that is switched off or out of range.")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def remove(drone: str, yes: bool, force: bool, as_json: bool) -> None:
    """Take DRONE out of the fleet.

    DRONE is a slot (3 or d03), a name or a device id. An armed drone is
    refused. The drone is asked to drop the fleet's radio key; when it confirms,
    its slot is free. A drone that is not heard cannot be asked and needs
    --force.

    Exits 3 when the drone did not confirm. Its slot then stays reserved until
    it does, or until `ados fleet release`.
    """
    member = find_drone(drone)
    if not yes:
        if not _can_ask(as_json):
            raise click.UsageError("Removing a drone needs --yes when nobody can answer.")
        click.confirm(
            f"Remove {label(member)}? It needs a new join file to come back.", abort=True
        )
    try:
        body = station_call(
            "DELETE",
            _member_path(member),
            params={"force": "true"} if force else None,
            timeout=_REMOVE_TIMEOUT,
        )
    except StationRefusal as exc:
        if exc.code != "E_DRONE_NOT_HEARD":
            raise
        raise click.ClickException(f"{exc.message} To do that, add --force.") from exc
    removed = body.get("removed") is True
    confirmed = body.get("confirmed") is True
    if as_json:
        echo_json(
            {
                "confirmed": confirmed,
                "device_id": member.get("device_id"),
                "reason": body.get("reason"),
                "removed": removed,
            }
        )
    elif confirmed:
        click.echo(f"Removed {label(member)}. Its slot is free.")
    elif removed:
        click.echo(
            f"Removed {label(member)}, not confirmed: {plain(body.get('reason') or '')}\n"
            "Its slot stays reserved, because the drone may still hold the fleet's radio key."
        )
    if not removed:
        raise click.ClickException(f"{label(member)} was not in the fleet any more.")
    if not confirmed:
        degraded()


@fleet_group.command("release")
@click.argument("drone")
@click.option("--yes", is_flag=True, help="Do not ask.")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def release(drone: str, yes: bool, as_json: bool) -> None:
    """Free the slot kept for DRONE, a removed drone that did not confirm.

    DRONE is a slot (3 or d03), a name or a device id. Do this only when that
    drone will not fly again before it was set up anew: it may still hold the
    fleet's radio key, and would then answer beside the next drone on its slot.
    """
    kept = pick_drone(rows(fleet_document(), "reserved"), drone, among=_AMONG_RESERVED)
    if not yes:
        if not _can_ask(as_json):
            raise click.UsageError("Releasing a slot needs --yes when nobody can answer.")
        click.confirm(
            f"Release the slot of {label(kept)}? If that drone comes back with its old "
            "settings, one command could reach two drones.",
            abort=True,
        )
    body = station_call("DELETE", f"{FLEET}/reserved/{kept.get('slot')}")
    released = body.get("released") is True
    if as_json:
        echo_json({"released": released, "slot": kept.get("slot")})
    elif released:
        click.echo(f"Released the slot of {label(kept)}.")
    if not released:
        raise click.ClickException(f"The slot of {label(kept)} was not reserved any more.")


@fleet_group.command("rename")
@click.argument("drone")
@click.argument("name")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def rename(drone: str, name: str, as_json: bool) -> None:
    """Give DRONE a new NAME.

    DRONE is a slot (3 or d03), a name or a device id.
    """
    if not name.strip():
        raise click.UsageError("The new name is empty.")
    member = find_drone(drone)
    renamed = station_call("PUT", _member_path(member), json_body={"name": name.strip()})
    if as_json:
        echo_json(renamed)
        return
    click.echo(f"{slot_tag(member)} is now called {plain(renamed.get('name') or name.strip())}.")


@fleet_group.command("rebalance")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def rebalance(as_json: bool) -> None:
    """Spread the drones evenly over the hotspots.

    A moved drone is off the air for a few seconds. Armed drones stay where they
    are; the command then exits 3.
    """
    members = rows(fleet_document(), "members")
    body = station_call("POST", f"{FLEET}/rebalance", timeout=_REBALANCE_TIMEOUT_S)
    skipped = body.get("skipped_armed")
    if as_json:
        echo_json(body)
    else:
        moved = names_of(members, body.get("moved"))
        click.echo(f"Moved {moved}." if moved else "No drone had to move.")
        if skipped:
            click.echo(
                f"Left alone because they are armed: {names_of(members, skipped)}. "
                "Run this again after they land."
            )
    if skipped:
        degraded()


__all__ = ["fleet_group"]
