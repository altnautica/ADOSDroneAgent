"""Vision pose encoders for the agent.

Two messages carry a vision plugin's pose toward the flight controller:

* VISION_POSITION_ESTIMATE (102)  — local-frame pose from CV
* ODOMETRY (331)                  — full odometry (pose + twist + covariance)

All functions take a sequence number from the caller. SEQ is a per
(sys_id, comp_id) monotonic counter outside the encoder's concern.

Wire field order is taken from each message's ordered field list as
published by the MAVLink generator (largest type size first), which is
not always the XML declaration order. The struct format strings below
reflect the wire order.
"""

from __future__ import annotations

import struct
from collections.abc import Sequence
from typing import Final

from ._framing import pack_v2

# Message ids
MSG_ID_VISION_POSITION_ESTIMATE: Final = 102
MSG_ID_ODOMETRY: Final = 331

# CRC_EXTRA values, dialect-fingerprinted. The upstream MAVLink generator
# computes these from the field-type + field-name digest, so they must
# match exactly for a frame to pass the receiver's checksum check.
CRC_VISION_POSITION_ESTIMATE: Final = 158
CRC_ODOMETRY: Final = 91

# Pre-built struct packers (wire order, little-endian).
_PACK_VPE = struct.Struct("<Qffffff21fB").pack
_PACK_ODOMETRY = struct.Struct("<Qfff4fffffff21f21fBBBBb").pack


def _check_len(name: str, seq: Sequence[float], expected: int) -> None:
    if len(seq) != expected:
        raise ValueError(f"{name} must have length {expected}, got {len(seq)}")


def encode_vision_position_estimate(
    sys_id: int,
    comp_id: int,
    seq: int,
    usec: int,
    x: float,
    y: float,
    z: float,
    roll: float,
    pitch: float,
    yaw: float,
    covariance: Sequence[float],
    reset_counter: int = 0,
) -> bytes:
    """Build a VISION_POSITION_ESTIMATE (102) v2 frame.

    `covariance` is the length-21 upper-triangular row-major matrix of
    the 6x6 pose covariance, as documented in common.xml.
    """
    _check_len("covariance", covariance, 21)
    payload = _PACK_VPE(usec, x, y, z, roll, pitch, yaw, *covariance, reset_counter)
    return pack_v2(
        msg_id=MSG_ID_VISION_POSITION_ESTIMATE, crc_extra=CRC_VISION_POSITION_ESTIMATE,
        payload=payload, sys_id=sys_id, comp_id=comp_id, seq=seq,
    )


def encode_odometry(
    sys_id: int,
    comp_id: int,
    seq: int,
    time_usec: int,
    frame_id: int,
    child_frame_id: int,
    x: float,
    y: float,
    z: float,
    q: Sequence[float],
    vx: float,
    vy: float,
    vz: float,
    rollspeed: float,
    pitchspeed: float,
    yawspeed: float,
    pose_covariance: Sequence[float],
    velocity_covariance: Sequence[float],
    reset_counter: int = 0,
    estimator_type: int = 0,
    quality: int = 0,
) -> bytes:
    """Build an ODOMETRY (331) v2 frame.

    `q` is the attitude quaternion in [w, x, y, z] order, length 4.
    `pose_covariance` and `velocity_covariance` are length-21 upper-
    triangular row-major matrices, per the ODOMETRY spec. Note that
    ArduPilot's external-nav consumer reads only the diagonal entries
    at indices 0, 6, 11, 15, 18, 20 of `pose_covariance`; populating
    the off-diagonals is fine but ignored on that consumer.
    """
    _check_len("q", q, 4)
    _check_len("pose_covariance", pose_covariance, 21)
    _check_len("velocity_covariance", velocity_covariance, 21)
    payload = _PACK_ODOMETRY(
        time_usec, x, y, z, *q, vx, vy, vz, rollspeed, pitchspeed, yawspeed,
        *pose_covariance, *velocity_covariance,
        frame_id, child_frame_id, reset_counter, estimator_type, quality,
    )
    return pack_v2(
        msg_id=MSG_ID_ODOMETRY, crc_extra=CRC_ODOMETRY,
        payload=payload, sys_id=sys_id, comp_id=comp_id, seq=seq,
    )
