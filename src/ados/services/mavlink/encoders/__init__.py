"""Pure-function MAVLink v2 encoders for vision pose injection.

Each encoder takes plain-Python primitives (and short numeric sequences
for fixed-length arrays such as quaternions and covariance matrices) and
returns a complete on-wire MAVLink v2 frame as ``bytes``. The encoders
hold no state: sequence numbers are passed in by the caller.
"""

from __future__ import annotations

from .vision import encode_odometry, encode_vision_position_estimate

__all__ = ["encode_odometry", "encode_vision_position_estimate"]
