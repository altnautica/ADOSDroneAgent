"""The board this node runs on, as the native half resolved it.

The supervisor resolves the board once per start (``ados-hal-probe``'s
``board_sidecar``) and publishes the fingerprint at ``/run/ados/board.json``
before it starts any service, so every Python caller (the API service, the
setup wizard, the CLI on a running node) finds it. Python reads that document
instead of matching the hardware a second time; the declarative blocks
(cameras, radios, displays, buttons) come from the profile YAML it names.

An absent or unreadable document reads as ``None``: the caller reports the
board as unknown rather than guessing one.
"""

from __future__ import annotations

import json
from dataclasses import fields
from pathlib import Path
from typing import Any

from ados.core.paths import BOARD_JSON
from ados.hal._detect_bindings import ButtonPins, EncoderPins
from ados.hal.detect import BoardInfo, BoardProfile, apply_variant, load_board_profile

__all__ = ["current_board", "current_profile", "read_fingerprint"]

_BOARD_INFO_FIELDS = {f.name for f in fields(BoardInfo)}


def read_fingerprint(path: Path | None = None) -> dict[str, Any] | None:
    """The board fingerprint document, or ``None`` when absent or unreadable."""
    try:
        doc = json.loads((path or BOARD_JSON).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return doc if isinstance(doc, dict) else None


def current_board(path: Path | None = None) -> BoardInfo | None:
    """The fingerprint as a ``BoardInfo``, or ``None`` without a document."""
    doc = read_fingerprint(path)
    if doc is None:
        return None
    known = {k: v for k, v in doc.items() if k in _BOARD_INFO_FIELDS}
    try:
        info = BoardInfo(**known)
    except TypeError:
        # A document missing a required field is not a board identity.
        return None
    if isinstance(info.buttons, dict):
        info.buttons = ButtonPins(**info.buttons)
    if isinstance(info.encoder, dict):
        info.encoder = EncoderPins(**info.encoder)
    return info


def current_profile(path: Path | None = None) -> BoardProfile | None:
    """The full profile the fingerprint names (``boards/<profile>.yaml``),
    with the same-device-tree variant applied for this board's core count.
    ``None`` without a document or when it names no profile."""
    doc = read_fingerprint(path)
    if doc is None:
        return None
    stem = doc.get("profile")
    if not isinstance(stem, str):
        return None
    profile = load_board_profile(stem)
    if profile is None:
        return None
    cores = doc.get("cpu_cores")
    return apply_variant(profile, cores) if isinstance(cores, int) else profile
