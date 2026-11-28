"""Plugin author SDK.

Re-exports the stable surface that hardware-driver and feature plugins
consume. Plugin code should import from this package, not from internal
agent modules.

The surface covers the plugin context handed to every lifecycle hook
(:class:`PluginContext` and its capability-gated facade types, for
annotating ``ctx``), the test harness, and the driver-layer base classes
for camera, gimbal, LiDAR, GPS, ESC, and payload actuator hardware.
"""

from __future__ import annotations

from ados.plugins.ipc.context import (
    ButtonClient,
    ConfigClient,
    EventsClient,
    FlightClient,
    LifecycleClient,
    MavlinkClient,
    MspClient,
    PluginContext,
    ProcessClient,
    TelemetryClient,
    ToolsClient,
    VideoClient,
)
from ados.sdk.cameras import (
    CAMERA_SELECTOR_AUTO,
    CAMERA_SELECTOR_BINDING,
    CAMERA_SELECTOR_CONTROL,
    primary_camera_id,
    resolve_camera_selection,
)
from ados.sdk.drivers import (
    CameraCandidate,
    CameraCapabilities,
    CameraDriver,
    CameraSession,
    DriverDeviceNotFound,
    DriverError,
    DriverPermissionDenied,
    EscCandidate,
    EscCapabilities,
    EscDriver,
    EscSession,
    EscTelemetry,
    FrameBuffer,
    GimbalCandidate,
    GimbalCapabilities,
    GimbalDriver,
    GimbalSession,
    GimbalState,
    GpsCandidate,
    GpsCapabilities,
    GpsDriver,
    GpsFix,
    GpsSession,
    LidarCandidate,
    LidarCapabilities,
    LidarDriver,
    LidarFrame,
    LidarPoint,
    LidarSession,
    PayloadActuatorDriver,
    PayloadCandidate,
    PayloadCapabilities,
    PayloadCommand,
    PayloadSession,
    PayloadState,
)
from ados.sdk.offload import (
    ExecutionTier,
    FreshnessGate,
    GateState,
    LockGate,
    LockState,
    ResolvedTier,
)
from ados.sdk.testing import (
    FakeVisionEngine,
    PluginTestHarness,
    load_fixture,
)
from ados.sdk.tracking import (
    DEFAULT_COAST_WINDOW_S,
    LOCK_LOCKED,
    LOCK_LOST,
    LOCK_UNCERTAIN,
    EffectiveLock,
    LockedTarget,
    LockedTargetTracker,
)
from ados.sdk.vision import (
    BoundingBox,
    Detection,
    DetectionBatch,
    Frame,
    FrameDescriptor,
    FrameFormat,
    ModelExecution,
    ModelKind,
    ModelMetadata,
    Odometry,
    Pose,
    RingLayout,
    VisionClient,
)

__all__ = [
    # Plugin context and its facades
    "PluginContext",
    "ButtonClient",
    "ConfigClient",
    "EventsClient",
    "FlightClient",
    "LifecycleClient",
    "MavlinkClient",
    "MspClient",
    "ProcessClient",
    "TelemetryClient",
    "ToolsClient",
    "VideoClient",
    # Camera binding (the camera-selector resolver)
    "CAMERA_SELECTOR_CONTROL",
    "CAMERA_SELECTOR_BINDING",
    "CAMERA_SELECTOR_AUTO",
    "primary_camera_id",
    "resolve_camera_selection",
    # Testing
    "PluginTestHarness",
    "FakeVisionEngine",
    "load_fixture",
    # Locked-target behaviour gate (shared by target-driven plugins)
    "LockedTargetTracker",
    "LockedTarget",
    "EffectiveLock",
    "LOCK_LOCKED",
    "LOCK_UNCERTAIN",
    "LOCK_LOST",
    "DEFAULT_COAST_WINDOW_S",
    # Perception-offload freshness/link gate and execution tiers
    "FreshnessGate",
    "GateState",
    "LockGate",
    "LockState",
    "ExecutionTier",
    "ResolvedTier",
    # Vision
    "VisionClient",
    "FrameFormat",
    "FrameDescriptor",
    "Frame",
    "RingLayout",
    "ModelKind",
    "ModelExecution",
    "ModelMetadata",
    "BoundingBox",
    "Detection",
    "DetectionBatch",
    "Pose",
    "Odometry",
    # Errors
    "DriverError",
    "DriverDeviceNotFound",
    "DriverPermissionDenied",
    # Camera
    "CameraDriver",
    "CameraSession",
    "CameraCandidate",
    "CameraCapabilities",
    "FrameBuffer",
    # Gimbal
    "GimbalDriver",
    "GimbalSession",
    "GimbalCandidate",
    "GimbalCapabilities",
    "GimbalState",
    # LiDAR
    "LidarDriver",
    "LidarSession",
    "LidarCandidate",
    "LidarCapabilities",
    "LidarFrame",
    "LidarPoint",
    # GPS
    "GpsDriver",
    "GpsSession",
    "GpsCandidate",
    "GpsCapabilities",
    "GpsFix",
    # ESC
    "EscDriver",
    "EscSession",
    "EscCandidate",
    "EscCapabilities",
    "EscTelemetry",
    # Payload actuator
    "PayloadActuatorDriver",
    "PayloadSession",
    "PayloadCandidate",
    "PayloadCapabilities",
    "PayloadCommand",
    "PayloadState",
]
