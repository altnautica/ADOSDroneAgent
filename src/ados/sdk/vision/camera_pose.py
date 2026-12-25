"""Where a camera pointed, and how wide it saw, when a frame was exposed."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

YAW_FRAME_VEHICLE = "vehicle"
YAW_FRAME_EARTH = "earth"


def _opt_float(raw: dict[str, Any], key: str) -> float | None:
    value = raw.get(key)
    return float(value) if value is not None else None


@dataclass(frozen=True)
class CameraPose:
    """One camera's pose (contract ``camera.pose.v1``), as the vision engine
    stamps it on a detection batch: read at the exposure of the batch's frame.

    The camera looks along its own forward axis. While ``stabilised``, the pitch
    is held against the horizon and the vehicle's roll and pitch do not turn the
    camera: camera to NED is ``Rz(heading) @ Ry(pitch)``, the heading being
    ``yaw_deg`` in the ``"earth"`` frame and the vehicle's yaw plus ``yaw_deg``
    in the ``"vehicle"`` frame. Otherwise the camera is fixed to the body and
    camera to NED is ``R(vehicle) @ Rz(yaw_deg) @ Ry(pitch)``.
    """

    camera_id: str
    stamp_ns: int
    """The instant the pose is for, host monotonic clock."""
    calibrated: bool
    """The camera's ``fov_deg`` and ``mount_pitch_deg`` are both set in the
    roster. ``False`` means "camera not calibrated": never range on it."""
    gimbal: bool
    """A gimbal carries the camera; ``False`` for one fixed to the airframe."""
    stabilised: bool
    yaw_frame: str
    """``"vehicle"`` (clockwise from the nose) or ``"earth"`` (from true
    north)."""
    pitch_deg: float | None
    """Negative looks down. ``None`` when it is not known."""
    yaw_deg: float | None
    """Clockwise seen from above. ``None`` when it is not known."""
    hfov_deg: float | None
    """Horizontal field of view after zoom. ``None`` when it is not known."""
    zoom: float | None
    """Zoom factor; 1.0 for a lens that never reports one, ``None`` when it is
    not known."""

    @property
    def usable(self) -> bool:
        """Whether a sighting can be placed in the world with this pose."""
        return (
            self.calibrated
            and self.pitch_deg is not None
            and self.yaw_deg is not None
            and self.hfov_deg is not None
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "camera_id": self.camera_id,
            "stamp_ns": int(self.stamp_ns),
            "calibrated": self.calibrated,
            "gimbal": self.gimbal,
            "stabilised": self.stabilised,
            "yaw_frame": self.yaw_frame,
            "pitch_deg": self.pitch_deg,
            "yaw_deg": self.yaw_deg,
            "hfov_deg": self.hfov_deg,
            "zoom": self.zoom,
        }

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> CameraPose:
        yaw_frame = str(raw["yaw_frame"])
        if yaw_frame not in (YAW_FRAME_VEHICLE, YAW_FRAME_EARTH):
            raise ValueError(f"unknown camera yaw frame {yaw_frame!r}")
        return cls(
            camera_id=str(raw["camera_id"]),
            stamp_ns=int(raw["stamp_ns"]),
            calibrated=bool(raw["calibrated"]),
            gimbal=bool(raw["gimbal"]),
            stabilised=bool(raw["stabilised"]),
            yaw_frame=yaw_frame,
            pitch_deg=_opt_float(raw, "pitch_deg"),
            yaw_deg=_opt_float(raw, "yaw_deg"),
            hfov_deg=_opt_float(raw, "hfov_deg"),
            zoom=_opt_float(raw, "zoom"),
        )
