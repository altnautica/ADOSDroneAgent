"""The schema of the board profile YAMLs, and their loader.

The native resolver (``ados-hal-probe``'s ``board_sidecar``) reads the profiles
leniently: an unknown or misplaced key is skipped, never an error. These strict
models are what catches one in review.
"""

from __future__ import annotations

import re
from pathlib import Path

import yaml

from tests.board_profile_schema.bindings import BoardVariant
from tests.board_profile_schema.models import BoardProfile
from tests.board_profile_schema.sections import (
    DisplayBinding,
    DisplayGpio,
    DisplaysSection,
    DisplayTouch,
)

__all__ = [
    "BOARDS_DIR",
    "BoardProfile",
    "DisplayBinding",
    "DisplayGpio",
    "DisplayTouch",
    "DisplaysSection",
    "apply_variant",
    "known_board_stems",
    "load_board_profile",
    "load_board_profiles",
]

BOARDS_DIR = Path(__file__).resolve().parents[2] / "src" / "ados" / "hal" / "boards"

# A profile stem is a filename slug; anything else names no profile.
_STEM = re.compile(r"^[A-Za-z0-9_-]+$")


def _parse(path: Path) -> BoardProfile | None:
    data = yaml.safe_load(path.read_text(encoding="utf-8"))
    if not data:
        return None
    profile = BoardProfile(**data)
    # The filename stem is the canonical board-override token; it is not a
    # YAML key, so it is stamped here.
    profile.stem = path.stem
    return profile


def load_board_profiles() -> list[BoardProfile]:
    """Every board profile YAML, validated, sorted by filename."""
    if not BOARDS_DIR.is_dir():
        return []
    return [p for f in sorted(BOARDS_DIR.glob("*.yaml")) if (p := _parse(f)) is not None]


def load_board_profile(stem: str) -> BoardProfile | None:
    """The validated profile ``boards/<stem>.yaml``, or ``None`` when ``stem``
    names no profile."""
    if not _STEM.match(stem):
        return None
    path = BOARDS_DIR / f"{stem}.yaml"
    if not path.is_file():
        return None
    return _parse(path)


def known_board_stems() -> list[str]:
    """Every legal ``/etc/ados/board_override`` value, sorted.

    The override grammar is the board-profile YAML filename stem
    (``cubie-a7s``, ``rock-5c-lite``) and nothing else: a legal slug,
    unambiguous, and what the shell scripts and the Rust sidecar writer can
    pass.
    """
    return sorted(p.stem for p in load_board_profiles() if p.stem)


def _select_variant(profile: BoardProfile, cpu_cores: int) -> BoardVariant | None:
    """The variant whose ``when`` holds for these facts, if any.

    An empty ``when`` never selects — a catch-all variant would rename every
    unit of the board silently.
    """
    for variant in profile.variants:
        if variant.when.cpu_cores is not None and variant.when.cpu_cores == cpu_cores:
            return variant
    return None


def apply_variant(profile: BoardProfile, cpu_cores: int) -> BoardProfile:
    """Return `profile` with its matching same-device-tree variant applied.

    Returned as a copy so the loaded profile stays the file's own content and a
    second resolution with different facts cannot see the first's overrides.
    """
    variant = _select_variant(profile, cpu_cores)
    if variant is None:
        return profile
    updates: dict[str, object] = {}
    if variant.name is not None:
        updates["name"] = variant.name
    if variant.soc is not None:
        updates["soc"] = variant.soc
    if variant.default_tier is not None:
        updates["default_tier"] = variant.default_tier
    if not updates:
        return profile
    return profile.model_copy(update=updates)
