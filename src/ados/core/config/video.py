"""Video pipeline configuration."""

from __future__ import annotations

from typing import Literal
from urllib.parse import urlsplit

from pydantic import BaseModel, ConfigDict, Field, field_validator

from ados.core.paths import RECORDINGS_DIR

from ._bounds import U32_MAX
from .wfb import WfbConfig

_NETWORK_SCHEMES = ("rtsp://", "rtsps://", "http://", "https://")


class CameraThumbnailProfile(BaseModel):
    """The non-hero encoder profile — what a drone streams while some OTHER
    drone holds the operator's attention.

    ADOS runs a whole fleet on ONE 20 MHz channel, so video is allocated by
    attention: exactly one drone is the "hero" and encodes at the full
    ``CameraConfig`` settings (1280x720 / 30 fps / 4000 kbps); every other
    registered drone drops to this profile. Both ride the existing p0 pipeline
    and the existing ``wfb_tx`` — switching restarts only the encoder, it adds
    no radio port, no second encoder process and no ground-side receiver.

    The measured airtime arithmetic these numbers exist to satisfy (bench:
    ch149, 20 MHz, MCS 1, 13.0 Mbps PHY):

    * 1 hero  = 4.165 Mbps payload x 1.5 FEC = 6.25 Mbps on air = **48%**
    * 1 control-only drone (telemetry + aux) = **2.4%**
    * 1 thumbnail's video = **~0.4%**

    So 1 hero + 23 thumbnails = 48 + 23*0.4 + 23*2.4 = **~112% at MCS 1** —
    still over the channel. Committed fleet size at MCS 1 alone is **8**
    (1 hero + 7 thumbnails = ~68%). Reaching 24 requires the adaptive-MCS
    ladder: at MCS 3 (26.0 Mbps) the same 24-drone fleet lands at ~56%.
    Do not read "24 drones" as a supported MCS-1 configuration.

    Mirrors the Rust ``CameraProfile`` in ``ados-video/src/config.rs``.
    """

    width: int = Field(default=320, ge=0, le=U32_MAX)
    height: int = Field(default=180, ge=0, le=U32_MAX)
    fps: int = Field(default=1, ge=0, le=U32_MAX)
    bitrate_kbps: int = Field(default=50, ge=0, le=U32_MAX)


class CameraConfig(BaseModel):
    source: str = "csi"
    codec: str = "h264"
    width: int = Field(default=1280, ge=160, le=3840)
    height: int = Field(default=720, ge=120, le=2160)
    fps: int = Field(default=30, ge=1, le=120)
    bitrate_kbps: int = Field(default=4000, ge=250, le=50_000)
    # Whether a primary camera is expected on this rig, for the supervisor's
    # camera USB-recovery reconciler. "auto" (default) treats a camera as
    # expected once one has enumerated successfully at least once (a persisted
    # last-known-good record exists), so a camera-less drone never triggers a
    # spurious recovery while a cold-boot enumeration failure still does.
    expected: Literal["auto", "true", "false"] = "auto"
    # The non-hero encoder profile. ``width`` / ``height`` / ``fps`` /
    # ``bitrate_kbps`` above ARE the hero profile (unchanged defaults); this
    # block is what the drone falls back to when the operator's attention is on
    # a different aircraft. See :class:`CameraThumbnailProfile` for the airtime
    # arithmetic that fixes these numbers.
    thumbnail: CameraThumbnailProfile = CameraThumbnailProfile()
    # Clockwise image rotation in degrees — 0 | 90 | 180 | 270, default 0. This
    # is an IMAGE transform applied before encode, distinct from the coarse
    # physical-mount ``orientation`` metadata (which the pipeline ignores).
    rotation: Literal[0, 90, 180, 270] = 0
    # Mirror the image horizontally before encode (default False).
    hflip: bool = False
    # Mirror the image vertically before encode (default False).
    vflip: bool = False
    # Encoder selection override: "auto" (default, probe the board) | "omx"
    # (Allwinner OMX hardware) | "v4l2m2m" (ffmpeg V4L2-M2M hardware) |
    # "software" (libx264). Mirror the Rust CameraConfig default.
    encoder: Literal["auto", "omx", "v4l2m2m", "software"] = "auto"
    # Keyframe (GOP) interval in frames; 0 (default) lets the encoder pick a
    # short low-latency GOP (0.5 s at the configured fps) so radio FEC recovers
    # fast. An explicit value is honoured as ``-g`` / ``key-int-max``.
    keyframe_interval: int = Field(default=0, ge=0, le=30)
    # Forward the camera's own compressed stream (an H.264 source) without
    # re-encoding it.
    passthrough: bool = False


class CameraMatch(BaseModel):
    """A physical fingerprint that re-pins a leg's logical ``id`` onto its
    current ``source`` device after a hot-plug / reboot renamed the device node.
    USB cameras carry a ``vid:pid[:serial]`` string; CSI cameras carry the sensor
    name plus the camera port index. Every field is optional — an absent match
    means the leg is pinned only by its ``source`` locator (a network URL never
    moves). Mirrors the Rust ``CameraMatch``.
    """

    usb: str | None = None
    csi_sensor: str | None = None
    csi_port: int | None = Field(default=None, ge=0, le=U32_MAX)


class CameraLeg(BaseModel):
    """One entry of the top-level ``cameras`` list — one physical camera. The
    video pipeline serves each as its own mediamtx path (and
    ``:8889/<id>/whep``); an absent list falls back to the single
    ``video.camera`` block. The primary leg is always served at the fixed
    ``main`` path; secondary legs keep their ids.

    ``id`` is the leg's immutable logical identity; ``source`` is its current
    locator; ``match`` re-pins ``source`` → ``id`` across a device rename.
    ``role`` is the rig role (``front_left``, ``front_right``, ``left``,
    ``right``, ``down``, ``up``, ``back``, ``nav``, ``texture``, ``primary``) or
    a stream label; ``primary`` (else the first leg) is the transport primary
    (the fixed ``main`` path / WFB / cloud). ``purpose`` is the consumer plane a
    plugin binds to. The management fields (``name`` / ``orientation`` /
    ``purpose`` / ``enabled`` / ``owner`` / ``fov_deg`` / ``mount_pitch_deg`` /
    ``calibration`` / ``match``) are metadata surfaced through the camera
    roster; the encode + radio pipeline reads none of them.

    ``capture: true`` hands the camera to the vision engine, the only process
    that then opens ``source`` (a V4L2 device or an ``rtsp://`` URL); the video
    pipeline encodes its frames off the frame bus instead. Mirrors the Rust
    ``CameraLeg`` (video) and ``CaptureCamera`` (vision).
    """

    id: str = "main"
    source: str = "csi"
    # Logical role: "primary" designates the WFB/cloud stream; any other value
    # (or absent) is a LAN-WHEP-only secondary. Absent on every leg → the first
    # leg is the primary.
    role: str | None = None
    codec: str = "h264"
    width: int = Field(default=1280, ge=0, le=U32_MAX)
    height: int = Field(default=720, ge=0, le=U32_MAX)
    fps: int = Field(default=30, ge=0, le=U32_MAX)
    bitrate_kbps: int = Field(default=4000, ge=0, le=U32_MAX)
    # --- Camera-roster management metadata (consumed by the roster + plugins,
    # never by the encode/radio pipeline; additive and default-safe). ---
    # Operator-facing display name for the roster.
    name: str | None = None
    # Coarse physical mount orientation: forward | down | back | left | right |
    # up | gimbal | custom. Enough for plugin binding, not full extrinsics.
    orientation: str | None = None
    # What the leg is FOR: feed | detect | navigation | precision-landing |
    # thermal | mapping | recording. A leg may serve several.
    purpose: list[str] = Field(default_factory=list)
    # Whether the operator has this leg enabled. Metadata in v1 (the pipeline does
    # not gate on it yet); default True so existing legs are unchanged.
    enabled: bool = True
    # Who declared this leg: "operator" or a plugin id. The merge-by-owner persist
    # keys on this so an operator write preserves plugin legs and vice versa.
    # Absent → treated as operator-owned.
    owner: str | None = None
    # Horizontal field of view in degrees, when known (informational).
    fov_deg: float | None = None
    # Mount pitch offset in degrees (e.g. a 45°-down inspection cam).
    mount_pitch_deg: float | None = None
    # A calibration reference (a profile name or a stored intrinsics id).
    calibration: str | None = None
    # Physical fingerprint that re-pins source → id across a device rename. Uses
    # the wire key ``match`` (a Python keyword), aliased to the ``camera_match``
    # attribute.
    camera_match: CameraMatch | None = Field(default=None, alias="match")
    # --- Encode-plane (image-transform + encoder-selection) keys. Unlike the
    # roster metadata above, these ARE read by the encode pipeline. All additive
    # + default-safe (mirror the Rust CameraLeg).
    # Clockwise image rotation in degrees — 0 | 90 | 180 | 270, default 0
    # (distinct from the coarse-mount ``orientation`` metadata above).
    rotation: Literal[0, 90, 180, 270] = 0
    hflip: bool = False
    vflip: bool = False
    encoder: Literal["auto", "omx", "v4l2m2m", "software"] = "auto"
    keyframe_interval: int = Field(default=0, ge=0, le=30)
    # --- Capture keys (read by the vision engine; `format` also by the frame-
    # bus encoder input).
    capture: bool = False
    format: Literal[
        "gray8", "gray16", "rgb24", "nv12", "yuv420p", "bayer", "bayer_rggb8", "bayer_rggb16"
    ] = "rgb24"
    # Manual exposure in microseconds; unset leaves auto exposure.
    exposure_us: int | None = Field(default=None, ge=1, le=U32_MAX)
    # Sensor gain control value; unset leaves the driver's.
    gain: float | None = None
    trigger: Literal["none", "hub", "fc"] = "none"
    # Hub trigger output wired to the camera; unset is the list index.
    trigger_channel: int | None = Field(default=None, ge=0, le=255)

    model_config = ConfigDict(populate_by_name=True)

    @field_validator("source")
    @classmethod
    def check_network_source(cls, value: str) -> str:
        """Refuse a malformed network URL, as the native consumers do. The
        message never quotes the URL, which may carry a password."""
        url = value.strip()
        if not url.startswith(_NETWORK_SCHEMES):
            return value
        if any(c.isspace() or not c.isprintable() for c in url):
            raise ValueError("a network camera URL cannot contain whitespace or control characters")
        try:
            parts = urlsplit(url)
            usable = bool(parts.hostname) and parts.port != 0
        except ValueError:
            usable = False
        if not usable:
            raise ValueError(
                "a network camera URL needs a host and, when it names a port, a numeric one"
            )
        return value


class RecordingConfig(BaseModel):
    enabled: bool = False
    path: str = RECORDINGS_DIR.as_posix()
    max_duration_minutes: int = Field(default=30, ge=0, le=U32_MAX)
    # How long finished segments are kept, as a duration (`24h`, `7d`).
    retention: str = "24h"


class UsbRecoveryConfig(BaseModel):
    """Camera USB-recovery tunables, consumed by the Rust supervisor's
    camera-recovery reconciler (it reads config.yaml directly; this model keeps
    Python from dropping the keys and documents the schema). Default-ON for
    detect + alert; destructive actions stay gated."""

    enabled: bool = True
    debounce_s: int = Field(default=20, ge=1, le=U32_MAX)
    # Fixed wait between recovery attempts. There is deliberately no attempt
    # ceiling: `max_attempts` used to gate an `exhausted` latch in the Rust
    # reconciler that could not clear without the attempts it stopped, so a
    # camera that did not come back within three rebinds was abandoned for the
    # rest of the boot. Both `max_attempts` and the escalating
    # `cooldown_schedule_s: [10, 30, 60]` are gone from the schema.
    #
    # A node whose file still carries either key loads fine (unknown keys are
    # ignored). Neither side reads them any more: the Rust reconciler reads
    # only `cooldown_s`, so a leftover `cooldown_schedule_s` has no effect.
    cooldown_s: int = Field(default=60, ge=1, le=U32_MAX)
    healthy_reset_s: int = Field(default=120, ge=1, le=U32_MAX)
    tick_interval_s: int = Field(default=5, ge=1, le=U32_MAX)
    # Opt-in: allow a shared-hub reset (boot-time-only, guard-gated) to recover a
    # camera that failed to enumerate on a hub it shares with the radio/FC.
    allow_hub_reset: bool = False
    boot_reset_window_s: int = Field(default=180, ge=1, le=U32_MAX)
    # Allow a clean per-port re-enable on an external hub that exposes per-port
    # power switching.
    allow_ppps: bool = True
    # Append usbcore.old_scheme_first=1 to the Pi boot cmdline (installer-applied)
    # as a reversible cold-boot enumeration aid. Default off (experiment).
    cold_boot_enum_aid: bool = False
    # Allow a reset of the hub the camera shares with the radio and flight
    # controller (a brief re-enumeration of both), gated on a disarmed FC.
    allow_shared_hub_reset: bool = False


class VisionTapConfig(BaseModel):
    """The decoded-frame tap the video service feeds the vision engine. The
    height of its frames follows from ``width`` and the shape of the primary
    camera's picture."""

    enabled: bool = False
    fps: int = Field(default=10, ge=0, le=U32_MAX)
    width: int = Field(default=640, ge=0, le=U32_MAX)
    format: str = "rgb24"
    sink: str = "/run/ados/vision-tap-main.sock"


class VideoConfig(BaseModel):
    mode: str = "wfb"
    wfb: WfbConfig = WfbConfig()
    camera: CameraConfig = CameraConfig()
    recording: RecordingConfig = RecordingConfig()
    usb_recovery: UsbRecoveryConfig = UsbRecoveryConfig()
    vision: VisionTapConfig = VisionTapConfig()
    # Overrides `agent.profile` for the video service's role; unset follows it.
    profile: str | None = None
