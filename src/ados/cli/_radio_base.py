"""Shared pieces of the ``ados radio`` CLI: signal formatters and the
``radio`` click group itself."""

from __future__ import annotations

from typing import Any

import click


def _rssi_color(rssi: float | None) -> str:
    """Map RSSI dBm to a plain colour name. None and weak signals are red."""
    if rssi is None:
        return "red"
    if rssi >= -65.0:
        return "green"
    if rssi >= -78.0:
        return "yellow"
    return "red"


def _format_rssi(rssi: float | None) -> str:
    if rssi is None:
        return "n/a"
    return f"{rssi:.1f} dBm"


def _format_int_or_dash(value: Any) -> str:
    if value is None or value == 0:
        return "—" if value is None else "0"
    return str(value)


@click.group("radio", help="Inspect and tune the WFB-ng radio link.")
def radio_group() -> None:
    pass
