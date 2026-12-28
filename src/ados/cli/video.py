"""``ados video``: what each drone of the fleet streams, and at what quality.

Every drone always sends a small picture. Focusing one adds its full-quality
stream for as long as somebody holds the focus; a tier fixes the size of the
small picture until it is set back to ``auto``.
"""

from __future__ import annotations

import os
import time
from typing import Any

import click

from ados.cli._fleet_api import (
    FLEET,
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

#: The name `focus --ttl` holds a focus under, so a later `unfocus` can end it.
_HOLDER = "cli"

#: A held focus is renewed well inside its lifetime, so one lost request does
#: not end it and a killed command does not keep it.
_LEASE_S = 15
_RENEW_S = 4.0

#: No new frame for this long means the picture stands still.
_STALE_FRAME_MS = 5000

_TIER_WORDS = {
    "main": "1280x720, 30 fps",
    "grid": "848x480, 15 fps",
    "low": "640x360, 10 fps",
    "thumb": "320x180, 1 fps",
}


@click.group("video", help="See and set what each drone of the fleet streams.")
def video_group() -> None:
    pass


def _video(member: dict[str, Any]) -> dict[str, Any]:
    video = member.get("video")
    return video if isinstance(video, dict) else {}


def _picture(member: dict[str, Any]) -> str:
    """``live``, ``frozen`` or ``none``: whether frames are arriving."""
    age = _video(member).get("last_frame_age_ms")
    if not isinstance(age, (int, float)):
        return "none"
    return "live" if age <= _STALE_FRAME_MS else "frozen"


@video_group.command("list")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def list_video(as_json: bool) -> None:
    """Show the video of every drone.

    Exits 3 when a drone's picture is missing or stands still.
    """
    document = fleet_document()
    members = rows(document, "members")
    found = document.get("summary")
    summary: dict[str, Any] = found if isinstance(found, dict) else {}
    if as_json:
        keys = ("slot", "device_id", "name", "bearer", "tier", "tier_pinned", "focus")
        echo_json(
            {
                "focus_used": summary.get("focus_used"),
                "focus_max": summary.get("focus_max"),
                "drones": [
                    {**{k: m.get(k) for k in keys}, "picture": _picture(m), "video": _video(m)}
                    for m in members
                ],
            }
        )
    elif members:
        print_table(
            ("DRONE", "NAME", "PICTURE", "TIER", "SET BY", "FOCUS", "SMALL", "FULL"),
            [
                (
                    slot_tag(m),
                    plain(m.get("name") or "-"),
                    _picture(m),
                    plain(m.get("tier") or "-"),
                    "you" if m.get("tier_pinned") else "auto",
                    "yes" if m.get("focus") else "-",
                    number(_video(m).get("grid_kbps"), " kbps"),
                    number(_video(m).get("main_kbps"), " kbps"),
                )
                for m in members
            ],
        )
        click.echo(
            f"{number(summary.get('focus_used'))} of {number(summary.get('focus_max'))} "
            "drones in focus."
        )
    else:
        click.echo("No drones yet. Add some with: ados fleet invite")
    if any(_picture(m) != "live" for m in members):
        degraded()


# --- focus ----------------------------------------------------------------------


def _hold(member: dict[str, Any], holder: str, ttl_s: int) -> dict[str, Any]:
    return station_call(
        "POST",
        f"{FLEET}/focus",
        json_body={"device_id": member.get("device_id"), "holder": holder, "ttl_s": ttl_s},
    )


def _release(member: dict[str, Any], holder: str) -> bool:
    params = {"device_id": str(member.get("device_id")), "holder": holder}
    return station_call("DELETE", f"{FLEET}/focus", params=params).get("released") is True


def _keep_focus(member: dict[str, Any], holder: str) -> str | None:
    """Renew the focus until Ctrl-C (returns ``None``) or until the ground
    station takes it away (returns why). A ground station that stops answering
    is asked again for as long as it takes."""
    silent = False
    while True:
        time.sleep(_RENEW_S)
        try:
            answer = _hold(member, holder, _LEASE_S)
        except click.ClickException as exc:
            if not silent:
                click.echo(f"{exc.message} Still trying.", err=True)
            silent = True
            continue
        if silent:
            click.echo("The ground station answers again.", err=True)
            silent = False
        if answer.get("granted") is not True:
            return plain(answer.get("reason") or "another drone took its place")


@video_group.command("focus")
@click.argument("drone")
@click.option(
    "--ttl",
    type=click.IntRange(5, 120),
    help="Hold it for this many seconds and return at once.",
)
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def focus(drone: str, ttl: int | None, as_json: bool) -> None:
    """Get full-quality video from DRONE until Ctrl-C.

    DRONE is a slot (3 or d03), a name or a device id. Exits 1 when there is no
    room for it, and 3 when the focus was lost before Ctrl-C.
    """
    members = rows(fleet_document(), "members")
    member = pick_drone(members, drone)
    holder = _HOLDER if ttl else f"{_HOLDER}-{os.getpid()}"
    lost: str | None = None
    try:
        answer = _hold(member, holder, ttl or _LEASE_S)
        granted = answer.get("granted") is True
        if as_json:
            echo_json(answer)
        if not granted:
            reason = plain(answer.get("reason") or "the ground station refused")
            raise click.ClickException(f"{label(member)} is not in focus: {reason}")
        if not as_json:
            released = names_of(members, answer.get("released"))
            if released:
                click.echo(f"Took the focus from {released} to make room.")
            until = f"for {ttl} seconds" if ttl else "until you press Ctrl-C"
            click.echo(f"{label(member)} sends full quality {until}.")
        if ttl:
            return
        lost = _keep_focus(member, holder)
    except KeyboardInterrupt:
        pass
    # Only a held focus gets here. Should this request fail, the focus ends by
    # itself within its lifetime.
    try:
        _release(member, holder)
    except click.ClickException:
        click.echo(f"The focus ends by itself within {_LEASE_S} seconds.", err=True)
    if lost is not None:
        click.echo(f"{label(member)} is no longer in focus: {lost}", err=True)
        degraded()
    if not as_json:
        click.echo(f"\n{label(member)} is back to its normal video.")


@video_group.command("unfocus")
@click.argument("drone")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def unfocus(drone: str, as_json: bool) -> None:
    """End a focus started with `ados video focus --ttl`.

    DRONE is a slot (3 or d03), a name or a device id. Exits 3 when somebody
    else still holds the drone in focus.
    """
    member = find_drone(drone)
    released = _release(member, _HOLDER)
    held_elsewhere = not released and bool(member.get("focus"))
    if as_json:
        echo_json(
            {
                "device_id": member.get("device_id"),
                "released": released,
                "held_elsewhere": held_elsewhere,
            }
        )
    elif released:
        click.echo(f"Ended the focus on {label(member)}.")
    elif held_elsewhere:
        click.echo(
            f"{label(member)} is held in focus by Mission Control or by another "
            "`ados video focus`. End it there."
        )
    else:
        click.echo(f"{label(member)} was not in focus.")
    if held_elsewhere:
        degraded()


# --- tier -----------------------------------------------------------------------


@video_group.command("tier")
@click.argument("drone")
@click.argument("tier", type=click.Choice(["thumb", "low", "grid", "auto"]))
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def set_tier(drone: str, tier: str, as_json: bool) -> None:
    """Fix the size of DRONE's always-on picture, or give it back with `auto`.

    DRONE is a slot (3 or d03), a name or a device id. From small to large:
    thumb, low, grid. For full quality use `ados video focus`. Exits 3 when the
    drone is offline and gets the setting later.
    """
    member = find_drone(drone)
    updated = station_call(
        "POST",
        f"{FLEET}/tier",
        json_body={
            "device_id": member.get("device_id"),
            "tier": None if tier == "auto" else tier,
        },
    )
    offline = member.get("bearer") not in ("wifi", "rtl")
    if as_json:
        echo_json(updated)
    else:
        if tier == "auto":
            click.echo(f"The ground station picks the video size of {label(member)} again.")
        else:
            click.echo(f"{label(member)} is fixed at {tier} ({_TIER_WORDS[tier]}).")
        if offline:
            click.echo("It is offline now and gets this when it is back.")
    if offline:
        degraded()


__all__ = ["video_group"]
