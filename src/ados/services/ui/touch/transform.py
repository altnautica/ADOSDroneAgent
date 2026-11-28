"""Saved touchscreen calibration reader.

The calibration file (``/etc/ados/touch.calib``) holds a 2x3 affine matrix
that maps raw ADS7846 ADC counts to LCD pixels::

    x_lcd = a * x_raw + b * y_raw + c
    y_lcd = d * x_raw + e * y_raw + f

:func:`load` reads it back, returning ``None`` when no usable fit exists.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

# On-disk schema version. Readers treat a version mismatch as "no fit"
# rather than trusting an unknown layout.
_CALIB_FILE_VERSION = 1


@dataclass(frozen=True)
class Affine:
    """A 2x3 affine matrix mapping raw ADC -> LCD pixels."""

    a: float
    b: float
    c: float
    d: float
    e: float
    f: float

    @classmethod
    def from_list(cls, values: list[float] | tuple[float, ...]) -> Affine:
        if len(values) != 6:
            raise ValueError(f"affine requires 6 values, got {len(values)}")
        a, b, c, d, e, f = (float(v) for v in values)
        return cls(a=a, b=b, c=c, d=d, e=e, f=f)


def load(path: Path) -> Affine | None:
    """Read the persisted affine from ``path``.

    Returns None when the file is missing, malformed, marked
    ``calibrated=False`` (a skip marker), or the version field doesn't
    match this build.
    """
    try:
        text = path.read_text()
    except OSError:
        return None
    try:
        data = json.loads(text)
    except json.JSONDecodeError:
        return None
    if not isinstance(data, dict):
        return None
    if data.get("version") != _CALIB_FILE_VERSION:
        return None
    if not data.get("calibrated"):
        return None
    matrix = data.get("matrix")
    if not isinstance(matrix, list) or len(matrix) != 6:
        return None
    try:
        return Affine.from_list(matrix)
    except (ValueError, TypeError):
        return None
