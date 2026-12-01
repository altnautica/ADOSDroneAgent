"""System-level service configuration (vision, logging, pairing, discovery, swarm, UI)."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field, model_validator

from ados.core.paths import FLIGHT_LOGS_DIR, PAIRING_JSON

from ._bounds import I64_MAX, I64_MIN, U8_MAX, U32_MAX
from ._hints import REBOOT_MODEL

# The inference backends the native vision engine selects between. A closed
# set: any other name used to fall through to the mock engine silently.
# `onnx-cuda` is the ONNX backend with ONNX Runtime's CUDA execution provider
# (a Jetson GPU); it runs on the CPU when the runtime carries no CUDA provider.
VisionBackend = Literal["auto", "rknn", "hailo", "onnx", "onnx-cuda", "mock"]

# When the engine runs its detector: only on a camera some consumer holds a
# lease on (`on_demand`), or on every captured camera (`always`).
VisionDetectionDemand = Literal["on_demand", "always"]


# The vision sub-models default the fields the native engine requires
# (`model_id`, `model_path`) to empty, so a partly written block never stops
# the Python services from loading; the engine refuses such an entry itself.
# The cameras the engine owns are the top-level `cameras` entries with
# `capture: true`.


class VisionDetectorConfig(BaseModel):
    """The detector the engine runs on the cameras detection is wanted on."""

    model_id: str = ""
    model_path: str = ""
    input_width: int = Field(default=640, ge=0, le=U32_MAX)
    input_height: int = Field(default=640, ge=0, le=U32_MAX)
    # Output-head layout: `yolo8` (empty is yolo8), `yolo5` or `yolox`.
    head: str = ""
    class_labels: list[str] = Field(default_factory=list)
    # Target inference rate per camera; 0 runs on every captured frame.
    rate_hz: float = Field(default=10.0, ge=0)
    # Higher runs first when several models are due at once.
    priority: int | None = Field(default=None, ge=0, le=U8_MAX)
    # Inference threads (ONNX Runtime intra-op; inter-op is one, and neither
    # spin-waits).
    threads: int = Field(default=2, ge=1, le=U32_MAX)
    # The model the crop pass around a designated subject runs, when not the
    # detector itself (the same detector at a smaller input).
    crop_model_path: str | None = None
    # The crop model's square input size; unset is the detector's input size,
    # or the size a self-describing model file states.
    crop_input_size: int | None = Field(default=None, ge=0, le=U32_MAX)
    # While a designated subject is tracked on its crop, how often the whole
    # frame runs; 0 runs it on every batch.
    full_frame_hz: float = Field(default=2.0, ge=0)


class VisionReidConfig(BaseModel):
    """The appearance (re-id) model loaded beside the detector."""

    model_id: str = ""
    model_path: str = ""
    input_width: int = Field(default=128, ge=0, le=U32_MAX)
    input_height: int = Field(default=256, ge=0, le=U32_MAX)


class VisionDepthConfig(BaseModel):
    """The monocular depth model behind the depth and surfaces layers. It runs
    on a camera only while a depth or surfaces lease is held there. With no
    block the engine looks for the default model in ``models_dir``."""

    enabled: bool = True
    model_id: str = "depth_anything_v2_small"
    # The model file; unset is the default file in `models_dir`.
    model_path: str | None = None
    # The default model reads 14-pixel patches: the multiple of 14 nearest
    # 256 x 192.
    input_width: int = Field(default=252, ge=0, le=U32_MAX)
    input_height: int = Field(default=196, ge=0, le=U32_MAX)
    # Runs per second per camera; unset is 2 on the CPU runtime, 5 on an
    # accelerator.
    rate_hz: float | None = Field(default=None, gt=0)
    # ONNX Runtime intra-op threads for the depth session.
    threads: int = Field(default=2, ge=1, le=U32_MAX)


class VisionSubjectConfig(BaseModel):
    """The designated subject's world estimate (``vision.subject.v1``)."""

    # How long, in seconds, the estimate may run on the subject's phone beacon
    # alone after vision last saw the subject; 0 keeps it from running on the
    # beacon alone (beside vision the beacon still fuses).
    beacon_only_max_s: float = Field(default=60.0, ge=0, le=3600)


class VisionConfig(BaseModel):
    # The vision engine reads its config when it starts.
    model_config = REBOOT_MODEL

    enabled: bool = False
    backend: VisionBackend = "auto"
    # Bench aid for the mock backend: emit one synthetic moving `person`
    # detection so detection consumers can be exercised without a model.
    mock_target: bool = False
    # The least confidence a detection keeps on the crop pass around a
    # designated subject and on a plugin's own inference; a whole-frame pass
    # keeps those at `whole_frame_conf` and up. 0.05 is the detector's decode
    # floor.
    confidence_threshold: float = Field(default=0.25, ge=0.05, le=1.0)
    whole_frame_conf: float = Field(default=0.45, ge=0.05, le=1.0)
    models_dir: str = "/opt/ados/models/vision"
    models_cache_max_mb: int = Field(default=500, ge=0, le=1_000_000)
    registry_url: str = "https://raw.githubusercontent.com/altnautica/ADOSMissionControlGCS/main/public/models/registry.json"
    # Overrides `agent.profile` for the engine; unset follows it.
    profile: str | None = None
    socket_dir: str = "/run/ados"
    downscale_width: int = Field(default=640, ge=0, le=U32_MAX)
    downscale_height: int = Field(default=480, ge=0, le=U32_MAX)
    slot_count: int = Field(default=4, ge=0, le=U32_MAX)
    shm_budget_mb: int = Field(default=64, ge=0, le=U32_MAX)
    tracker_enabled: bool = False
    reid_enabled: bool = False
    reid_model_id: str | None = None
    designate_camera: str | None = None
    detector: VisionDetectorConfig | None = None
    reid: VisionReidConfig | None = None
    detection_demand: VisionDetectionDemand = "on_demand"
    # Seconds of detection an operator designation holds on its camera.
    designate_hold_s: float = Field(default=30.0, ge=0)
    # ffmpeg threads each RTSP decoder runs on.
    decode_threads: int = Field(default=1, ge=1, le=U32_MAX)
    # Detections whose box covers more than this fraction of the frame are
    # dropped before tracking (a person that close is under a metre from the
    # lens); 1 keeps every box.
    max_box_area_frac: float = Field(default=0.5, gt=0, le=1)
    depth: VisionDepthConfig = VisionDepthConfig()
    subject: VisionSubjectConfig = VisionSubjectConfig()
    # On a node following the simulator's clock, a result of a simulated frame
    # is released this long after the frame's sim time (the bench writes the
    # measured p50 of a real-time take of the same profile); unset, the
    # detector's own measured latency.
    sim_latency_ms: int | None = Field(default=None, ge=0, le=U32_MAX)


class LogStoreConfig(BaseModel):
    """The durable local logging and telemetry store — the black box.

    **Off by default, deliberately.** Measured on a drone, the node wrote
    904 KB/s with the store running and 49 KB/s with it stopped: the store is
    roughly 96% of everything reaching the card, and the largest single lump of
    space it occupies. Cards were filling and corrupting, and nodes were being
    reflashed, largely because of it.

    Turning it off is a real capability regression and is not dressed up as
    anything else: while it is off the node has no durable flight recorder, and
    ``journalctl`` is the log of record. That is why the persistent journal is
    kept — with the store gone it is the only thing that survives a reboot.

    Turning it back on is this one key plus a restart, never a reinstall: the
    binary is installed either way and the installer reconciles the unit to
    match on the next run.
    """

    enabled: bool = False


class SimulationConfig(BaseModel):
    """Whether this node is running against a simulator.

    Set by whoever wires the node to a simulated flight controller and camera.
    The status routes report it as ``sim`` so a ground station can mark the node
    as simulated. Off unless set explicitly.
    """

    enabled: bool = False
    # Which clock the agent's control loops run on: `wall` (default) or `sim`,
    # the World Engine sim-clock feed (`simclock.v1`). `sim` needs `enabled`.
    clock: Literal["wall", "sim"] = "wall"
    # UDP `host:port` base of the sim-clock feed (default 127.0.0.1:14650). Each
    # agent process listens on its own port: the pilot on it, the log store on
    # +1, the plugin relay on +2, the MAVLink router's control lanes on +3.
    clock_feed: str | None = None
    # `follow` runs on the broadcast time; `lockstep` also acknowledges each grant.
    clock_mode: Literal["follow", "lockstep"] = "follow"


class LoggingConfig(BaseModel):
    model_config = REBOOT_MODEL

    level: Literal["debug", "info", "warning", "error", "critical"] = "info"
    max_size_mb: int = Field(default=50, ge=1, le=4096)
    keep_count: int = Field(default=5, ge=1, le=100)
    flight_log_dir: str = FLIGHT_LOGS_DIR.as_posix()
    store: LogStoreConfig = LogStoreConfig()


class PairingConfig(BaseModel):
    model_config = REBOOT_MODEL

    state_path: str = PAIRING_JSON.as_posix()
    convex_url: str = ""  # Convex HTTP endpoint for cloud pairing
    beacon_interval: int = Field(default=30, ge=5, le=3600)  # seconds
    heartbeat_interval: int = Field(default=60, ge=5, le=3600)  # seconds
    # Cloud pair beacon publishes the unpaired agent's short-lived
    # pair code to ``convex_url`` so a GCS reached from any network
    # (e.g. command.altnautica.com) can claim by code. Loop runs only
    # while unpaired and gates on a non-empty ``convex_url`` — air-gap
    # operators get a clean opt-out by setting ``server.mode = "local"``
    # which clears the URL and stops every cloud-touching task at the
    # same gate.
    beacon_enabled: bool = True


class DiscoveryConfig(BaseModel):
    model_config = REBOOT_MODEL

    mdns_enabled: bool = True
    service_type: str = "_ados._tcp.local."


class WifiDirectConfig(BaseModel):
    enabled: bool = False
    interface: str = ""


class SwarmFlockConfig(BaseModel):
    """Olfati-Saber alpha-lattice flocking weights.

    The three gains are integer PERCENTAGES of the underlying float
    weight (``cohesion = 40`` means 0.40): the GCS config primitives
    carry no float field, so expressing them as bounded integers keeps
    one validation path on both sides. A consumer divides by 100.
    """

    cohesion: int = Field(default=40, ge=0, le=200)
    alignment: int = Field(default=60, ge=0, le=200)
    separation_gain: int = Field(default=150, ge=0, le=200)
    # Neighbours beyond this range contribute nothing to the flocking
    # terms; ``neighbors`` further caps how many of the nearest ones
    # are weighted, so a dense cluster cannot dominate the solution.
    radius_m: int = Field(default=30, ge=1, le=500)
    neighbors: int = Field(default=7, ge=1, le=24)


class SwarmSeparationConfig(BaseModel):
    """Collision-avoidance layer — the one swarm layer that is a safety
    function rather than a behaviour.

    ``radius_m`` is where repulsion starts; ``hard_m`` is where the
    horizontal solution is abandoned for a deterministic climb-and-hold.
    ``hard_m`` must stay below ``radius_m`` or repulsion never engages
    before the hard floor does.
    """

    radius_m: int = Field(default=8, ge=1, le=200)
    hard_m: int = Field(default=4, ge=1, le=200)

    @model_validator(mode="after")
    def _hard_below_radius(self) -> SwarmSeparationConfig:
        if self.hard_m >= self.radius_m:
            raise ValueError(
                "swarm.separation.hard_m must be less than "
                "swarm.separation.radius_m"
            )
        return self


class SwarmTasksConfig(BaseModel):
    """Consensus-based task allocation (CBBA) participation.

    ``enabled`` is the operator's switch. The two assignment fields are
    AGENT-WRITTEN status mirrors persisted into the config tree (the
    same pattern ``video.wfb.paired_with_device_id`` uses), so a surface
    reading the config can show the current assignment without a second
    transport. Both stay ``None`` until a swarm runtime writes them —
    never a fabricated default.
    """

    enabled: bool = False
    assigned_task_id: str | None = None
    bundle_position: int | None = Field(default=None, ge=I64_MIN, le=I64_MAX)


class SwarmConfig(BaseModel):
    # The swarm bus reads its config when it starts.
    model_config = REBOOT_MODEL

    enabled: bool = False
    wifi_direct: WifiDirectConfig = WifiDirectConfig()
    role: str = "auto"
    # Closed set, matching the built-in formation generators. A free
    # string here was typo-prone and silently produced no formation at
    # all, so the model rejects an unknown name at load time.
    default_formation: Literal[
        "line", "column", "wedge", "grid", "circle"
    ] = "line"
    default_spacing: int = Field(default=10, ge=1, le=10_000)
    # The operator-commandable behaviour mode, set per node or fanned
    # across a selection from the GCS. Hard separation and operator
    # direct command are precedence LEVELS the runtime arbitrates into,
    # not modes anyone commands, so neither is a value here.
    mode: Literal["hold", "flocking", "formation"] = "hold"
    flock: SwarmFlockConfig = SwarmFlockConfig()
    separation: SwarmSeparationConfig = SwarmSeparationConfig()
    tasks: SwarmTasksConfig = SwarmTasksConfig()


# Mirrors `ados.setup.models.UiConfig` shape so the persisted YAML
# round-trips through both the setup-facade payload model and the
# top-level config model. Defined inline (not imported from setup) so
# `ados.core.config` stays free of inbound dependencies on the setup
# package and the import graph remains a tree, not a cycle.
class UiConfig(BaseModel):
    """UI presentation settings persisted on disk.

    `theme` drives the SPI LCD dashboard palette. The native display
    service reads it on every render tick, so a flip from `dark` to
    `light` takes effect immediately without a service restart.
    """

    theme: Literal["dark", "light"] = "dark"
