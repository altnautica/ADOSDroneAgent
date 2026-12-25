"""``ados hardware`` CLI subcommand tree.

Tiny operator-facing surface for the persisted hardware-check
snapshot. The two commands today:

* ``ados hardware show`` — print the current snapshot. Useful from
  a serial console or SSH session where the GCS isn't open.
* ``ados hardware bust-cache`` — delete the persisted snapshot so
  the next API call re-probes. Wired to ``udev`` add/remove rules
  so a hot-plugged camera or FC pen cable is reflected on the
  dashboard within ~one polling tick instead of waiting for the
  30 s TTL to expire.

The CLI never blocks on a probe itself; it only manipulates the
on-disk snapshot. The agent does the actual probing on the next
read.
"""

from __future__ import annotations

import json
from datetime import datetime, timezone
from typing import Any

import click

from ados.core.paths import HARDWARE_STATE_PATH


def _read_snapshot() -> dict[str, Any] | None:
    """The snapshot the agent persisted, or ``None`` when absent or unreadable."""
    try:
        data = json.loads(HARDWARE_STATE_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) and isinstance(data.get("items"), list) else None


@click.group("hardware", help="Inspect and bust the hardware-check cache.")
def hardware_group() -> None:
    pass


@hardware_group.command("show", help="Print the persisted hardware snapshot.")
@click.option("--json", "as_json", is_flag=True, help="Machine-readable output.")
def show(as_json: bool) -> None:
    snap = _read_snapshot()
    if snap is None:
        if as_json:
            click.echo(json.dumps({"ok": False, "kind": "no_snapshot"}))
        else:
            click.echo("No hardware snapshot persisted yet.")
            click.echo(f"Snapshot path: {HARDWARE_STATE_PATH}")
        raise click.exceptions.Exit(code=1)

    if as_json:
        click.echo(json.dumps(snap, sort_keys=True))
        return

    age_str = "?"
    try:
        ts = datetime.fromisoformat(str(snap.get("last_run") or ""))
        if ts.tzinfo is None:
            ts = ts.replace(tzinfo=timezone.utc)
        age = int((datetime.now(tz=ts.tzinfo) - ts).total_seconds())
        age_str = f"{age}s ago"
    except ValueError:
        pass

    ground_role = snap.get("ground_role")
    click.echo(
        f"Profile: {snap.get('profile', '?')}"
        + (f" / {ground_role}" if ground_role else "")
        + f"  (last_run {age_str})"
    )
    icon = {
        "ok": "OK ",
        "warning": "WARN",
        "missing": "MISS",
        "checking": "... ",
        "unknown": "?  ",
    }
    items = [i for i in snap["items"] if isinstance(i, dict)]
    for title, required in (("Required:", True), ("Optional:", False)):
        rows = [i for i in items if bool(i.get("required")) is required]
        if rows:
            click.echo(title)
        for item in rows:
            tag = icon.get(item.get("state", ""), "?  ")
            label, detail = str(item.get("label", "")), str(item.get("detail", ""))
            click.echo(f"  [{tag}] {label:30s} {detail[:60]}")


@hardware_group.command(
    "bust-cache",
    help=(
        "Invalidate the persisted hardware snapshot so the next API "
        "call re-probes. Used by udev rules on USB add/remove."
    ),
)
@click.option("--quiet", is_flag=True, help="Suppress success message.")
def bust_cache(quiet: bool) -> None:
    try:
        HARDWARE_STATE_PATH.unlink(missing_ok=True)
    except OSError as exc:
        raise click.ClickException(f"could not clear the snapshot: {exc}") from exc
    if not quiet:
        click.echo("Hardware cache cleared. Next API call will re-probe.")
