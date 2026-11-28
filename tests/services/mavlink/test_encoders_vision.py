"""Round-trip tests for the vision pose encoders.

Each encoder is exercised with non-trivial field values so empty-byte
truncation, quaternion and covariance unpacking all get a genuine
workout. The reference decoder is pymavlink, which is already a runtime
dependency of the agent.
"""

from __future__ import annotations

import math

import pytest

from ados.services.mavlink.encoders import (
    encode_odometry,
    encode_vision_position_estimate,
)
from ados.services.mavlink.encoders._wire_generated import MESSAGES
from ados.services.mavlink.encoders.vision import (
    MSG_ID_ODOMETRY,
    MSG_ID_VISION_POSITION_ESTIMATE,
)


def _ramp(n: int) -> list[float]:
    """A length-n list of monotonically increasing floats, useful for
    covariance matrices where we want every byte position to vary."""
    return [0.5 + 0.25 * i for i in range(n)]


# ──────────────────── VISION_POSITION_ESTIMATE (102) ──────────────────


def test_vision_position_estimate_round_trip(decoder):
    cov = _ramp(21)
    frame = encode_vision_position_estimate(
        sys_id=1, comp_id=196, seq=4,
        usec=1_000_000,
        x=1.0, y=2.0, z=-3.5,
        roll=0.1, pitch=-0.2, yaw=0.3,
        covariance=cov,
        reset_counter=7,
    )
    msg = decoder(frame)
    assert msg.get_type() == "VISION_POSITION_ESTIMATE"
    assert msg.usec == 1_000_000
    assert math.isclose(msg.x, 1.0)
    assert math.isclose(msg.z, -3.5)
    assert msg.reset_counter == 7
    assert msg.get_srcSystem() == 1
    assert msg.get_srcComponent() == 196
    assert msg.get_seq() == 4
    for got, want in zip(msg.covariance, cov):
        assert math.isclose(got, want, rel_tol=1e-6)


def test_vision_position_estimate_rejects_bad_covariance():
    with pytest.raises(ValueError, match="covariance"):
        encode_vision_position_estimate(
            sys_id=1, comp_id=196, seq=0,
            usec=0, x=0, y=0, z=0, roll=0, pitch=0, yaw=0,
            covariance=[0.0] * 20,  # too short
        )


# ─────────────────────────── ODOMETRY (331) ───────────────────────────


def test_odometry_round_trip(decoder):
    q = [1.0, 0.0, 0.0, 0.0]  # identity quaternion
    pose_cov = _ramp(21)
    vel_cov = [0.01 * i for i in range(21)]
    frame = encode_odometry(
        sys_id=1, comp_id=197, seq=11,
        time_usec=3_000_000,
        frame_id=1, child_frame_id=8,
        x=0.5, y=-0.25, z=-1.0,
        q=q,
        vx=0.1, vy=0.0, vz=0.0,
        rollspeed=0.0, pitchspeed=0.0, yawspeed=0.0,
        pose_covariance=pose_cov,
        velocity_covariance=vel_cov,
        reset_counter=3,
        estimator_type=2,
        quality=88,
    )
    msg = decoder(frame)
    assert msg.get_type() == "ODOMETRY"
    assert msg.frame_id == 1
    assert msg.child_frame_id == 8
    assert msg.reset_counter == 3
    assert msg.estimator_type == 2
    assert msg.quality == 88
    for got, want in zip(msg.q, q):
        assert math.isclose(got, want)
    # Spot-check the diagonal entries ArduPilot actually reads.
    for idx in (0, 6, 11, 15, 18, 20):
        assert math.isclose(msg.pose_covariance[idx], pose_cov[idx], rel_tol=1e-6)


def test_odometry_rejects_bad_q():
    with pytest.raises(ValueError, match="q"):
        encode_odometry(
            sys_id=1, comp_id=197, seq=0,
            time_usec=0, frame_id=0, child_frame_id=0,
            x=0, y=0, z=0,
            q=[1.0, 0.0, 0.0],  # only 3
            vx=0, vy=0, vz=0,
            rollspeed=0, pitchspeed=0, yawspeed=0,
            pose_covariance=[0.0] * 21,
            velocity_covariance=[0.0] * 21,
        )


def test_mavlink_wire_table_matches_pymavlink():
    """The generated wire table (from the vendored MAVLink XML) must agree
    with pymavlink's dialect on every message both define: a CRC_EXTRA
    drift would make every frame fail a real receiver's checksum. pymavlink
    may carry an older revision, which lacks some newer messages and later
    extension fields, so the full length is only bounded below."""
    from pymavlink.dialects.v20 import ardupilotmega as ap

    shared = [mid for mid in MESSAGES if mid in ap.mavlink_map]
    assert MSG_ID_VISION_POSITION_ESTIMATE in shared
    assert MSG_ID_ODOMETRY in shared
    for mid in shared:
        wire, ref = MESSAGES[mid], ap.mavlink_map[mid]
        assert (wire.id, wire.name) == (mid, ref.msgname)
        assert wire.crc_extra == ref.crc_extra, wire.name
        assert wire.min_len <= ref.unpacker.size <= wire.max_len, wire.name


def test_pack_v2_refuses_a_short_payload():
    from ados.services.mavlink.encoders._framing import pack_v2

    with pytest.raises(ValueError, match="ODOMETRY payload must be 233 bytes"):
        pack_v2(msg_id=MSG_ID_ODOMETRY, payload=b"\x01" * 230, sys_id=1, comp_id=1, seq=0)
    with pytest.raises(ValueError, match="not in the MAVLink wire table"):
        pack_v2(msg_id=0xABCDE, payload=b"\x01", sys_id=1, comp_id=1, seq=0)
