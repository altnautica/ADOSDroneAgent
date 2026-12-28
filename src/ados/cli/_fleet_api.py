"""What ``ados fleet``, ``ados video`` and ``ados network hotspot | router`` share.

They all drive the ground station's HTTP routes and use the same exit codes:
0 done, 1 failed, 2 the command line cannot be used, 3 done but something is
not right (a drone is offline, a hotspot is down, the router cannot be used).
"""

from __future__ import annotations

import json
import re
from typing import Any, NoReturn

import click

from ados.cli import _agent_http

EXIT_DEGRADED = 3

GROUND_STATION = "/api/v1/ground-station"
FLEET = f"{GROUND_STATION}/fleet"

_SLOT = re.compile(r"[dD]?0*([1-9]\d{0,2})")

BEARER_WORDS = {"wifi": "WiFi", "rtl": "radio", "none": "offline"}


class StationRefusal(click.ClickException):
    """A request the ground station refused, with the code it gave."""

    def __init__(self, message: str, code: str | None) -> None:
        super().__init__(message)
        self.code = code


def degraded() -> NoReturn:
    raise click.exceptions.Exit(code=EXIT_DEGRADED)


def echo_json(value: Any) -> None:
    click.echo(json.dumps(value, indent=2, sort_keys=True))


def error_parts(body: dict[str, Any]) -> tuple[str | None, str | None]:
    """``(code, message)`` from any of the error bodies the agent answers with:
    ``{detail: {error: {code, message}}}``, ``{error: code, detail | message}``
    and ``{detail: text}``."""
    detail = body.get("detail")
    nested = detail.get("error") if isinstance(detail, dict) else None
    if isinstance(nested, dict):
        code, message = nested.get("code"), nested.get("message")
    else:
        code = body.get("error")
        message = detail if isinstance(detail, str) else body.get("message")
    return (
        code if isinstance(code, str) else None,
        message if isinstance(message, str) and message else None,
    )


def station_call(
    method: str,
    path: str,
    *,
    json_body: Any = None,
    params: dict[str, str] | None = None,
    timeout: float = _agent_http.JSON_TIMEOUT,
) -> dict[str, Any]:
    """Call a ground-station route and return its body; any refusal becomes a
    sentence and exit code 1."""
    status, body = _agent_http.request(
        method, path, json_body=json_body, params=params, timeout=timeout, check=False
    )
    if 200 <= status < 300:
        return body
    code, message = error_parts(body)
    if code == "E_PROFILE_MISMATCH":
        raise click.ClickException(
            "This node is not a ground station. Run this command on the ground "
            "station the drones connect to."
        )
    if message and message != "Not Found":
        raise StationRefusal(message, code)
    if status == 404:
        raise click.ClickException(
            "This agent does not know that request. Update it with: sudo ados update"
        )
    raise click.ClickException(f"The agent answered with an error ({code or status}).")


def fleet_document() -> dict[str, Any]:
    """The ground station's view of its hotspots, router, radios and drones."""
    return station_call("GET", f"{FLEET}/members")


def rows(document: dict[str, Any], key: str) -> list[dict[str, Any]]:
    """The objects in the list ``document[key]``."""
    value = document.get(key)
    return [r for r in value if isinstance(r, dict)] if isinstance(value, list) else []


def slot_tag(member: dict[str, Any]) -> str:
    slot = member.get("slot")
    return f"d{slot:02d}" if isinstance(slot, int) else "d??"


def plain(value: Any) -> str:
    """``value`` as one line of printable text. A drone names itself, so its
    name must not be able to drive the terminal."""
    return "".join(c if c.isprintable() else "?" for c in str(value))


def label(member: dict[str, Any]) -> str:
    """How a drone is named in a sentence: ``d03 (north-1)``."""
    return f"{slot_tag(member)} ({plain(member.get('name') or member.get('device_id'))})"


def pick_drone(
    members: list[dict[str, Any]],
    wanted: str,
    among: str = "No drone called '{}' in this fleet. See them with: ados fleet list",
) -> dict[str, Any]:
    """The one drone ``wanted`` names, by slot (``3``, ``d03``), name or device
    id. Naming none (said as ``among``), or more than one, is a usage error."""
    text = wanted.strip()
    match = _SLOT.fullmatch(text)
    slot = int(match.group(1)) if match else None
    found = [
        m
        for m in members
        if m.get("device_id") == text
        or (slot is not None and m.get("slot") == slot)
        or str(m.get("name") or "").casefold() == text.casefold() != ""
    ]
    if len(found) == 1:
        return found[0]
    if not found:
        raise click.UsageError(among.format(wanted))
    options = ", ".join(f"{slot_tag(m)} = {plain(m.get('device_id'))}" for m in found)
    raise click.UsageError(
        f"'{wanted}' fits more than one drone ({options}). Use the device id."
    )


def find_drone(wanted: str) -> dict[str, Any]:
    return pick_drone(rows(fleet_document(), "members"), wanted)


def names_of(members: list[dict[str, Any]], device_ids: Any) -> str:
    """``device_ids`` as the names an operator knows, comma separated."""
    known = {m.get("device_id"): label(m) for m in members}
    ids = device_ids if isinstance(device_ids, list) else []
    return ", ".join(known.get(i) or plain(i) for i in ids)


def number(value: Any, unit: str = "", digits: int = 0) -> str:
    """A reading for a table; a dash when it could not be read."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return "-"
    return f"{value:.{digits}f}{unit}"


def print_table(header: tuple[str, ...], body: list[tuple[str, ...]]) -> None:
    """Left-aligned columns, each as wide as its widest cell."""
    widths = [max(len(r[i]) for r in (header, *body)) for i in range(len(header))]
    for row in (header, *body):
        cells = (cell.ljust(w) for cell, w in zip(row, widths, strict=True))
        click.echo("  ".join(cells).rstrip())
