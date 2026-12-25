"""Tests for the Python vision SDK surface.

Covers the wire contract (msgpack field names that must match the shared
frame-transport contract byte for byte so Python and Rust plugins read and
publish the same wire), the seqlock ring read path, the FakeVisionEngine
delivery (in-process and end-to-end through the real client over a file-backed
ring), pose/odometry frame building, and capability gating.
"""

from __future__ import annotations

import math
import struct

import msgpack
import pytest

from ados.plugins.errors import CapabilityDenied, PluginError
from ados.sdk.testing import FakeVisionEngine
from ados.sdk.testing.stubs import FakeIpcClient
from ados.sdk.vision import (
    POSE_COVARIANCE_LEN,
    VIO_COMPONENT_ID,
    BoundingBox,
    CameraPose,
    Detection,
    DetectionBatch,
    DetectionHead,
    Frame,
    FrameDescriptor,
    FrameFormat,
    Keypoint,
    ModelExecution,
    ModelKind,
    ModelMetadata,
    Odometry,
    Pose,
    RingLayout,
    VisionClient,
    _RingResolver,
    read_slot,
    write_slot,
)

# ---------------------------------------------------------------------------
# Wire contract: field names match the shared frame-transport contract.
# ---------------------------------------------------------------------------


def _unpack(blob: bytes) -> dict:
    return msgpack.unpackb(blob, raw=False)


def test_frame_format_values_are_the_lowercase_wire_strings():
    assert FrameFormat.RGB24.value == "rgb24"
    assert FrameFormat.NV12.value == "nv12"
    assert FrameFormat.YUV420P.value == "yuv420p"


def test_frame_bytes_matches_format():
    assert FrameFormat.RGB24.frame_bytes(640, 480) == 640 * 480 * 3
    assert FrameFormat.NV12.frame_bytes(640, 480) == 640 * 480 * 3 // 2
    assert FrameFormat.YUV420P.frame_bytes(1280, 720) == 1280 * 720 * 3 // 2
    assert FrameFormat.GRAY8.frame_bytes(640, 480) == 640 * 480
    assert FrameFormat.GRAY16.frame_bytes(640, 480) == 640 * 480 * 2
    assert FrameFormat.BAYER_RGGB8.frame_bytes(641, 481) == 641 * 481
    assert FrameFormat.BAYER_RGGB16.frame_bytes(640, 480) == 640 * 480 * 2


def test_frame_descriptor_msgpack_field_names_match_rust():
    d = FrameDescriptor(
        camera_id="uvc-0",
        frame_id=42,
        ts_ns=1_700_000_000_000,
        width=640,
        height=480,
        format=FrameFormat.RGB24,
        shm_name="ados-vision-uvc-0",
        slot=3,
        seq=1234,
        byte_len=640 * 480 * 3,
    )
    raw = _unpack(d.to_msgpack())
    # Exactly the Rust FrameDescriptor field set (absent options omitted).
    assert set(raw.keys()) == {
        "v",
        "camera_id",
        "frame_id",
        "ts_ns",
        "timebase",
        "width",
        "height",
        "format",
        "shm_name",
        "slot",
        "seq",
        "byte_len",
    }
    assert raw["v"] == 2
    # format is the lowercase string the Rust serde(rename_all="lowercase") emits.
    assert raw["format"] == "rgb24"
    assert raw["frame_id"] == 42
    assert raw["byte_len"] == 640 * 480 * 3
    # Round-trips byte-identically.
    assert FrameDescriptor.from_msgpack(d.to_msgpack()) == d


def test_frame_descriptor_v2_optional_fields_and_formats_round_trip():
    for fmt in (
        FrameFormat.GRAY8,
        FrameFormat.GRAY16,
        FrameFormat.BAYER_RGGB8,
        FrameFormat.BAYER_RGGB16,
    ):
        d = FrameDescriptor(
            camera_id="cam0",
            frame_id=1,
            ts_ns=5,
            width=640,
            height=480,
            format=fmt,
            shm_name="ados-vision-cam0",
            slot=0,
            seq=1,
            byte_len=fmt.frame_bytes(640, 480),
            ts_sensor_ns=123,
            exposure_ns=4_000_000,
            trigger_seq=77,
            timebase=1,
        )
        assert FrameDescriptor.from_msgpack(d.to_msgpack()) == d


def test_frame_descriptor_v1_is_rejected():
    v1 = {
        "v": 1, "camera_id": "uvc-0", "frame_id": 1, "ts_ms": 0, "width": 8,
        "height": 8, "format": "rgb24", "shm_name": "r", "slot": 0, "seq": 1,
        "byte_len": 192,
    }
    with pytest.raises(ValueError):
        FrameDescriptor.from_dict(v1)


def test_model_metadata_msgpack_field_names_match_rust():
    m = ModelMetadata(
        id="com.example.weeds",
        kind=ModelKind.DETECTION,
        execution=ModelExecution.ENGINE_RUN,
        input_width=640,
        input_height=480,
        input_format=FrameFormat.RGB24,
        output_classes=["weed", "crop"],
        model_path="/opt/ados/models/vision/weeds.onnx",
    )
    raw = _unpack(m.to_msgpack())
    assert set(raw.keys()) == {
        "id",
        "kind",
        "execution",
        "input_width",
        "input_height",
        "input_format",
        "output_classes",
        "model_path",
        "head",
    }
    # Enum wire strings match the Rust renames.
    assert raw["kind"] == "detection"
    assert raw["execution"] == "engine_run"
    assert raw["input_format"] == "rgb24"
    assert raw["output_classes"] == ["weed", "crop"]
    # The output-head layout defaults to the current YOLOv8 export.
    assert raw["head"] == "yolo8"
    assert ModelMetadata.from_msgpack(m.to_msgpack()) == m


def test_model_kind_and_execution_wire_strings():
    assert ModelKind.TRACKING.value == "tracking"
    assert ModelExecution.PLUGIN_SIDE.value == "plugin_side"


def test_detection_batch_msgpack_field_names_match_rust():
    b = DetectionBatch(
        model_id="com.example.weeds",
        camera_id="uvc-0",
        frame_id=7,
        ts_ms=1_700_000_000_000,
        detections=[
            Detection(
                bbox=BoundingBox(x=12.0, y=20.0, width=64.0, height=32.0),
                class_label="weed",
                confidence=0.87,
                track_id=None,
            )
        ],
    )
    raw = _unpack(b.to_msgpack())
    assert set(raw.keys()) == {
        "v",
        "model_id",
        "camera_id",
        "frame_id",
        "ts_ms",
        "detections",
    }
    det = raw["detections"][0]
    assert set(det.keys()) == {
        "bbox",
        "class_label",
        "confidence",
        "track_id",
        "assoc_confidence",
        "lock_state",
    }
    assert set(det["bbox"].keys()) == {"x", "y", "width", "height"}
    assert det["class_label"] == "weed"
    assert det["track_id"] is None
    # The optional lock fields default-absent: present as keys but nil.
    assert det["assoc_confidence"] is None
    assert det["lock_state"] is None
    assert DetectionBatch.from_msgpack(b.to_msgpack()) == b


def test_model_kind_new_variants_are_lowercase_wire_strings():
    assert ModelKind.POSE.value == "pose"
    assert ModelKind.DEPTH.value == "depth"
    assert ModelKind.REID.value == "reid"
    assert DetectionHead.YOLO8.value == "yolo8"
    assert DetectionHead.YOLO5.value == "yolo5"
    assert DetectionHead.YOLOX.value == "yolox"


def test_detection_batch_carries_frame_size_both_ways():
    # The Rust engine stamps the source frame's pixel size on the batch so a
    # consumer scales the pixel-space boxes to the rendered frame instead of
    # guessing. The Python SDK must read it back (previously it was dropped).
    rust_shaped = {
        "v": 3,
        "model_id": "m",
        "camera_id": "uvc-0",
        "frame_id": 3,
        "ts_ms": 5,
        "frame_width": 1280,
        "frame_height": 720,
        "detections": [],
    }
    batch = DetectionBatch.from_dict(rust_shaped)
    assert batch.frame_width == 1280
    assert batch.frame_height == 720
    # And a Python-produced batch carries the dims on the wire and round-trips.
    produced = DetectionBatch(
        model_id="m",
        camera_id="uvc-0",
        frame_id=3,
        ts_ms=5,
        detections=[],
        frame_width=1280,
        frame_height=720,
    )
    raw = _unpack(produced.to_msgpack())
    assert raw["frame_width"] == 1280
    assert raw["frame_height"] == 720
    assert DetectionBatch.from_msgpack(produced.to_msgpack()) == produced


def test_detection_batch_camera_pose_and_sensor_time_both_ways():
    # The engine stamps the camera's pose at the frame's exposure and, for a
    # simulated frame, its simulation time; both are omitted when absent.
    bare = {
        "v": 3,
        "model_id": "m",
        "camera_id": "front",
        "frame_id": 3,
        "ts_ms": 9_000,
        "detections": [],
    }
    batch = DetectionBatch.from_dict(bare)
    assert batch.ts_sensor_ms is None
    assert batch.camera_pose is None
    raw = _unpack(batch.to_msgpack())
    for key in ("ts_sensor_ms", "camera_pose"):
        assert key not in raw

    rust_shaped = {
        **bare,
        "ts_sensor_ms": 42_123,
        "camera_pose": {
            "camera_id": "front",
            "stamp_ns": 9_000_000_000,
            "calibrated": True,
            "gimbal": True,
            "stabilised": True,
            "yaw_frame": "earth",
            "pitch_deg": -15.0,
            "yaw_deg": 40.0,
            "hfov_deg": 43.5,
            "zoom": 2.0,
        },
    }
    batch = DetectionBatch.from_dict(rust_shaped)
    assert batch.ts_sensor_ms == 42_123
    pose = batch.camera_pose
    assert pose is not None and pose.usable
    assert (pose.pitch_deg, pose.yaw_deg, pose.hfov_deg) == (-15.0, 40.0, 43.5)
    assert _unpack(batch.to_msgpack()) == rust_shaped
    assert DetectionBatch.from_msgpack(batch.to_msgpack()) == batch


@pytest.mark.parametrize(
    "missing",
    [
        {"calibrated": False},
        {"pitch_deg": None},
        {"yaw_deg": None},
        {"hfov_deg": None, "zoom": None},
    ],
)
def test_a_camera_pose_with_anything_unknown_is_not_usable(missing):
    known = {
        "camera_id": "main",
        "stamp_ns": 1,
        "calibrated": True,
        "gimbal": False,
        "stabilised": False,
        "yaw_frame": "vehicle",
        "pitch_deg": -20.0,
        "yaw_deg": 0.0,
        "hfov_deg": 70.0,
        "zoom": 1.0,
    }
    assert CameraPose.from_dict(known).usable
    assert not CameraPose.from_dict({**known, **missing}).usable
    with pytest.raises(ValueError):
        CameraPose.from_dict({**known, "yaw_frame": "moon"})


def test_detection_multi_object_track_fields_both_ways():
    # The engine's multi-object tracker stamps a track state on every tracked
    # detection and the designated subject's appearance id; both are omitted
    # when absent, so an older producer's detection reads back unchanged.
    plain = Detection(bbox=None, class_label="person", confidence=0.8)
    raw = plain.to_dict()
    assert "track_state" not in raw and "appearance_id" not in raw
    assert Detection.from_dict(raw) == plain

    tracked = Detection(
        bbox=BoundingBox(x=1.0, y=2.0, width=3.0, height=4.0),
        class_label="person",
        confidence=0.8,
        track_id=12,
        track_state="lost",
        appearance_id=3,
    )
    raw = tracked.to_dict()
    assert raw["track_state"] == "lost"
    assert raw["appearance_id"] == 3
    assert Detection.from_dict(raw) == tracked


def test_frame_descriptor_camera_geometry_round_trips_and_is_omitted_when_absent():
    d = FrameDescriptor(
        camera_id="front",
        frame_id=1,
        ts_ns=5,
        width=8,
        height=8,
        format=FrameFormat.RGB24,
        shm_name="ados-vision-front",
        slot=0,
        seq=1,
        byte_len=192,
    )
    raw = _unpack(d.to_msgpack())
    assert "hfov_deg" not in raw and "mount_pitch_deg" not in raw
    stamped = FrameDescriptor.from_dict(
        {**raw, "hfov_deg": 87.0, "mount_pitch_deg": -15.0}
    )
    assert stamped.hfov_deg == 87.0
    assert stamped.mount_pitch_deg == -15.0
    assert FrameDescriptor.from_msgpack(stamped.to_msgpack()) == stamped


def test_percept_typed_fields_round_trip():
    # A rich percept carrying a mask, keypoints, a depth, and a world position
    # survives the msgpack wire byte-for-byte.
    det = Detection(
        bbox=BoundingBox(10.0, 12.0, 30.0, 40.0),
        class_label="person",
        confidence=0.88,
        track_id=9,
        assoc_confidence=0.7,
        lock_state="locked",
        mask=[[10.0, 12.0], [40.0, 12.0], [40.0, 52.0], [10.0, 52.0]],
        keypoints=[Keypoint(25.0, 18.0, 0.9), Keypoint(25.0, 40.0, 0.6)],
        depth=4.5,
        world_pos=[12.5, -3.0, 1.2],
    )
    back = Detection.from_dict(det.to_dict())
    assert back == det
    assert len(back.mask) == 4
    assert back.keypoints == [Keypoint(25.0, 18.0, 0.9), Keypoint(25.0, 40.0, 0.6)]
    assert back.depth == 4.5
    assert back.world_pos == [12.5, -3.0, 1.2]


def test_boxless_percept_round_trips():
    # A percept with no 2D box (a mask/depth-only reading) omits bbox on the
    # wire and reads back as None.
    det = Detection(
        bbox=None,
        class_label="region",
        confidence=0.5,
        mask=[[0.0, 0.0], [100.0, 0.0], [50.0, 100.0]],
        depth=2.0,
    )
    raw = det.to_dict()
    assert "bbox" not in raw
    back = Detection.from_dict(raw)
    assert back == det
    assert back.bbox is None


def test_detection_predating_percept_fields_defaults_none():
    # A producer that predates the mask/keypoints/depth/world_pos fields decodes
    # with them defaulting to None (skip-when-absent forward compatibility).
    raw = {
        "bbox": {"x": 0.0, "y": 0.0, "width": 5.0, "height": 5.0},
        "class_label": "target",
        "confidence": 0.6,
        "track_id": 1,
        "assoc_confidence": None,
        "lock_state": "locked",
    }
    det = Detection.from_dict(raw)
    assert det.mask is None
    assert det.keypoints is None
    assert det.depth is None
    assert det.world_pos is None


def test_detection_dict_shape_aligns_with_sidecar_protocol():
    # The inference sidecar emits the same bbox/detection field names; a
    # detection decoded from a sidecar-shaped mapping must round-trip.
    from ados.services.vision.sidecar_protocol import detection_dict

    raw = detection_dict(
        x=1.0, y=2.0, width=3.0, height=4.0,
        class_label="weed", confidence=0.9, track_id=7,
    )
    det = Detection.from_dict(raw)
    assert det == Detection(
        bbox=BoundingBox(1.0, 2.0, 3.0, 4.0),
        class_label="weed",
        confidence=0.9,
        track_id=7,
    )
    # The optional lock fields default-absent on both sides.
    assert det.assoc_confidence is None
    assert det.lock_state is None
    # And the round-trip back to a dict preserves the contract keys.
    assert det.to_dict() == raw

    # When the sidecar scores association, the lock fields round-trip too.
    raw_locked = detection_dict(
        x=1.0, y=2.0, width=3.0, height=4.0,
        class_label="weed", confidence=0.9, track_id=7,
        assoc_confidence=0.55, lock_state="uncertain",
    )
    det_locked = Detection.from_dict(raw_locked)
    assert det_locked.assoc_confidence == 0.55
    assert det_locked.lock_state == "uncertain"
    assert det_locked.to_dict() == raw_locked


# ---------------------------------------------------------------------------
# Ring layout + seqlock read path (ports the Rust framebus logic).
# ---------------------------------------------------------------------------


def test_ring_header_round_trips():
    layout = RingLayout.for_frame(4, 64, 48, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    assert RingLayout.read_header(region) == layout


def test_ring_header_magic_and_version_bytes():
    layout = RingLayout.for_frame(2, 4, 4, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    # "ADV1": magic 0x41445631 LE, version 1 LE.
    magic, version = struct.unpack("<IH", bytes(region[0:6]))
    assert magic == 0x41445631
    assert version == 1


def test_write_then_read_returns_the_frame():
    layout = RingLayout.for_frame(4, 8, 8, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    frame = bytes(range(layout.slot_bytes % 256)) + bytes(
        layout.slot_bytes - (layout.slot_bytes % 256)
    )
    frame = frame[: layout.slot_bytes]
    seq = 9
    slot = seq % layout.slot_count
    write_slot(region, layout, slot, seq, frame)
    assert read_slot(region, layout, slot, seq) == frame


def test_stale_seq_reads_none():
    layout = RingLayout.for_frame(2, 4, 4, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    write_slot(region, layout, 0, 10, bytes([1, 2, 3]))
    assert read_slot(region, layout, 0, 11) is None


def test_recycled_slot_is_detected_as_torn():
    layout = RingLayout.for_frame(1, 4, 4, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    write_slot(region, layout, 0, 100, bytes([7, 7, 7, 7]))
    write_slot(region, layout, 0, 101, bytes([8, 8, 8, 8]))
    # A consumer still holding the old descriptor sees the new seq and drops.
    assert read_slot(region, layout, 0, 100) is None
    assert read_slot(region, layout, 0, 101) == bytes([8, 8, 8, 8])


def test_oversized_payload_rejected():
    layout = RingLayout.for_frame(2, 2, 2, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    with pytest.raises(ValueError):
        write_slot(region, layout, 0, 1, bytes(layout.slot_bytes + 1))


def test_slot_out_of_range_rejected():
    layout = RingLayout.for_frame(2, 2, 2, FrameFormat.RGB24)
    region = bytearray(layout.total_len())
    layout.write_header(region)
    with pytest.raises(ValueError):
        write_slot(region, layout, 2, 1, bytes([0]))


def test_header_rejects_foreign_magic():
    region = bytearray(64)
    assert RingLayout.read_header(region) is None


# ---------------------------------------------------------------------------
# FakeVisionEngine: in-process delivery.
# ---------------------------------------------------------------------------


async def test_fake_engine_delivers_a_solid_frame_to_the_callback():
    engine = FakeVisionEngine("uvc-0", 4, 4, FrameFormat.RGB24)
    seen: list[Frame] = []
    engine.on_frame(lambda f: seen.append(f))

    engine.push_solid(0x42)
    assert await engine.deliver_all() == 1

    assert len(seen) == 1
    assert seen[0].descriptor.camera_id == "uvc-0"
    assert seen[0].descriptor.frame_id == 1
    assert len(seen[0].pixels) == engine.frame_bytes()
    assert all(b == 0x42 for b in seen[0].pixels)


async def test_fake_engine_delivers_frames_in_order():
    engine = FakeVisionEngine("uvc-0", 2, 2, FrameFormat.RGB24)
    ids: list[int] = []
    engine.on_frame(lambda f: ids.append(f.descriptor.frame_id))

    engine.push_solid(1)
    engine.push_solid(2)
    engine.push_solid(3)
    assert await engine.deliver_all() == 3
    assert ids == [1, 2, 3]


async def test_fake_engine_supports_async_callbacks():
    engine = FakeVisionEngine("uvc-0", 2, 2, FrameFormat.RGB24)
    seen: list[bytes] = []

    async def handler(frame: Frame) -> None:
        seen.append(frame.pixels)

    engine.on_frame(handler)
    engine.push_solid(0x09)
    assert await engine.deliver_all() == 1
    assert seen and all(b == 0x09 for b in seen[0])


async def test_fake_engine_push_dir_reads_raw_frames_in_name_order(tmp_path):
    (tmp_path / "b.bin").write_bytes(bytes([2] * 12))
    (tmp_path / "a.raw").write_bytes(bytes([1] * 12))
    (tmp_path / "skip.txt").write_bytes(b"not a frame")

    engine = FakeVisionEngine("uvc-0", 2, 2, FrameFormat.RGB24)  # 12-byte frames
    assert engine.push_dir(tmp_path) == 2

    first_bytes: list[int] = []
    engine.on_frame(lambda f: first_bytes.append(f.pixels[0]))
    await engine.deliver_all()
    # a.raw (value 1) sorts before b.bin (value 2).
    assert first_bytes == [1, 2]


def test_fake_engine_captures_published_detections():
    engine = FakeVisionEngine("uvc-0", 2, 2, FrameFormat.RGB24)
    batch = DetectionBatch(
        model_id="com.example.weeds",
        camera_id="uvc-0",
        frame_id=1,
        ts_ms=1,
        detections=[
            Detection(
                bbox=BoundingBox(0.0, 0.0, 1.0, 1.0),
                class_label="weed",
                confidence=0.5,
            )
        ],
    )
    engine.capture(batch)
    assert engine.captured_detections() == [batch]
    engine.clear_captured()
    assert engine.captured_detections() == []


# ---------------------------------------------------------------------------
# FakeVisionEngine: end-to-end through the real VisionClient + file-backed ring.
# ---------------------------------------------------------------------------


@pytest.mark.posix
async def test_end_to_end_frame_reaches_plugin_handler_through_real_client():
    engine = FakeVisionEngine.with_shm_dir("uvc-0", 4, 4, FrameFormat.RGB24)
    try:
        seen: list[Frame] = []
        await engine.attach(lambda f: seen.append(f))

        engine.push_solid(0xAB)
        engine.push_solid(0xCD)
        assert await engine.deliver_all() == 2

        # The frames travelled the production path: descriptor over a
        # vision.deliver event, ring mapped read-only from a file, slot read
        # through the seqlock. The plugin handler receives correct pixels.
        assert [f.descriptor.frame_id for f in seen] == [1, 2]
        assert all(b == 0xAB for b in seen[0].pixels)
        assert all(b == 0xCD for b in seen[1].pixels)
        assert len(seen[0].pixels) == engine.frame_bytes()
    finally:
        engine.close()


async def test_end_to_end_camera_filter_drops_other_cameras():
    engine = FakeVisionEngine.with_shm_dir("uvc-0", 2, 2, FrameFormat.RGB24)
    try:
        seen: list[Frame] = []
        # Subscribe only to a different camera id; frames must be filtered.
        await engine.attach(lambda f: seen.append(f), camera_id="uvc-9")
        engine.push_solid(0x11)
        await engine.deliver_all()
        assert seen == []
    finally:
        engine.close()


def _ring_file(path, layout: RingLayout, frames: dict[int, bytes]) -> None:
    """Create ``path`` as a new ring file (a new inode, the way an engine start
    re-creates its rings) holding ``frames`` keyed by sequence."""
    region = bytearray(layout.total_len())
    layout.write_header(region)
    for seq, pixels in frames.items():
        write_slot(region, layout, seq % layout.slot_count, seq, pixels)
    path.unlink(missing_ok=True)
    path.write_bytes(bytes(region))


@pytest.mark.posix
def test_resolver_follows_a_ring_the_engine_replaced(tmp_path):
    # An engine restart unlinks each ring and re-creates it under the same
    # name with its sequence starting over; a cached mapping of the old file
    # must not keep a subscriber silent, nor hand it the old run's pixels.
    layout = RingLayout.for_frame(4, 4, 4, FrameFormat.RGB24)
    path = tmp_path / "ados-vision-uvc-0"

    def desc(seq: int) -> FrameDescriptor:
        return FrameDescriptor(
            camera_id="uvc-0", frame_id=seq, ts_ns=seq, width=4, height=4,
            format=FrameFormat.RGB24, shm_name=path.name,
            slot=seq % layout.slot_count, seq=seq, byte_len=layout.slot_bytes,
        )

    resolver = _RingResolver(shm_dir=tmp_path)
    try:
        # First run: more frames than slots, so every slot is past seq 1.
        _ring_file(path, layout, {s: bytes([s]) * 48 for s in range(1, 7)})
        first = resolver.resolve(desc(6))
        assert first is not None and first.pixels == bytes([6]) * 48

        _ring_file(path, layout, {1: bytes([0xB1]) * 48})
        after = resolver.resolve(desc(1))
        assert after is not None
        assert after.pixels == bytes([0xB1]) * 48
        # The same descriptor resolved again (a second subscription) still
        # resolves.
        again = resolver.resolve(desc(1))
        assert again is not None and again.pixels == bytes([0xB1]) * 48
    finally:
        resolver.close()


# ---------------------------------------------------------------------------
# VisionClient RPC shaping + capability gating (over FakeIpcClient).
# ---------------------------------------------------------------------------


def _ipc(caps: set[str]) -> FakeIpcClient:
    return FakeIpcClient(plugin_id="com.example.vision", granted_capabilities=caps)


async def test_register_model_sends_blob_under_correct_cap():
    ipc = _ipc({"vision.model.register"})
    client = VisionClient(ipc)
    model = ModelMetadata(
        id="com.example.weeds",
        kind=ModelKind.DETECTION,
        execution=ModelExecution.PLUGIN_SIDE,
        input_width=320,
        input_height=320,
        input_format=FrameFormat.RGB24,
    )
    await client.register_model(model)
    method, args = ipc.requests[-1]
    assert method == "vision.register_model"
    # The blob is the model's named-field msgpack; decodes back to the model.
    assert ModelMetadata.from_msgpack(args["model"]) == model


async def test_register_model_denied_without_cap():
    client = VisionClient(_ipc(set()))
    model = ModelMetadata(
        id="m", kind=ModelKind.DETECTION, execution=ModelExecution.PLUGIN_SIDE,
        input_width=8, input_height=8, input_format=FrameFormat.RGB24,
    )
    with pytest.raises(CapabilityDenied):
        await client.register_model(model)


async def test_infer_passes_descriptor_and_decodes_detections():
    ipc = _ipc({"vision.model.register"})
    # Stage the engine's infer reply: the model's batch as a msgpack blob,
    # matching the wire the host returns.
    reply = DetectionBatch(
        model_id="com.example.weeds",
        camera_id="uvc-0",
        frame_id=1,
        ts_ms=1,
        detections=[
            Detection(
                bbox=BoundingBox(1.0, 2.0, 3.0, 4.0),
                class_label="weed",
                confidence=0.9,
                track_id=7,
            )
        ],
    )
    ipc.set_response("vision.infer", {"batch": reply.to_msgpack()})
    client = VisionClient(ipc)

    descriptor = FrameDescriptor(
        camera_id="uvc-0", frame_id=1, ts_ns=1, width=4, height=4,
        format=FrameFormat.RGB24, shm_name="ados-vision-uvc-0",
        slot=1, seq=1, byte_len=48,
    )
    frame = Frame(descriptor=descriptor, pixels=bytes(48))
    out = await client.infer("com.example.weeds", frame)

    method, args = ipc.requests[-1]
    assert method == "vision.infer"
    assert args["model_id"] == "com.example.weeds"
    assert FrameDescriptor.from_msgpack(args["descriptor"]) == descriptor
    assert out == [
        Detection(
            bbox=BoundingBox(1.0, 2.0, 3.0, 4.0),
            class_label="weed",
            confidence=0.9,
            track_id=7,
        )
    ]


async def test_infer_reply_without_a_batch_is_an_error():
    # An engine answer the client cannot read is not "no detections".
    ipc = _ipc({"vision.model.register"})
    client = VisionClient(ipc)
    descriptor = FrameDescriptor(
        camera_id="uvc-0", frame_id=1, ts_ns=1, width=2, height=2,
        format=FrameFormat.RGB24, shm_name="r", slot=0, seq=1, byte_len=12,
    )
    with pytest.raises(PluginError, match="batch"):
        await client.infer("m", Frame(descriptor, bytes(12)))


async def test_publish_detection_sends_batch_blob_under_correct_cap():
    ipc = _ipc({"vision.detection.publish"})
    client = VisionClient(ipc)
    batch = DetectionBatch(
        model_id="m", camera_id="uvc-0", frame_id=1, ts_ms=1,
        detections=[
            Detection(BoundingBox(0, 0, 1, 1), "weed", 0.5)
        ],
    )
    await client.publish_detection(batch)
    method, args = ipc.requests[-1]
    assert method == "vision.publish_detection"
    assert DetectionBatch.from_msgpack(args["batch"]) == batch


async def test_publish_one_builds_a_batch_from_the_frame():
    ipc = _ipc({"vision.detection.publish"})
    client = VisionClient(ipc)
    descriptor = FrameDescriptor(
        camera_id="uvc-3", frame_id=12, ts_ns=99_000_000, width=2, height=2,
        format=FrameFormat.RGB24, shm_name="r", slot=0, seq=12, byte_len=12,
    )
    det = Detection(BoundingBox(1, 1, 2, 2), "crop", 0.7)
    await client.publish_one("m", Frame(descriptor, bytes(12)), det)
    _, args = ipc.requests[-1]
    sent = DetectionBatch.from_msgpack(args["batch"])
    assert sent.camera_id == "uvc-3"
    assert sent.frame_id == 12
    assert sent.ts_ms == 99
    assert sent.detections == [det]


async def test_subscribe_frames_denied_without_cap():
    client = VisionClient(_ipc({"event.subscribe"}))
    with pytest.raises(CapabilityDenied):
        await client.subscribe_frames(lambda _f: None)


async def test_subscribe_detections_denied_without_cap():
    client = VisionClient(_ipc(set()))
    with pytest.raises(CapabilityDenied):
        await client.subscribe_detections(lambda _b: None)


async def test_subscribe_detections_sends_rpc_and_delivers_batches_in_order():
    ipc = _ipc({"vision.detection.subscribe"})
    client = VisionClient(ipc)
    seen: list[DetectionBatch] = []

    async def handler(batch: DetectionBatch) -> None:
        seen.append(batch)

    await client.subscribe_detections(handler)
    # The gated subscribe RPC went out under the subscribe capability.
    method, args = ipc.requests[-1]
    assert method == "vision.subscribe_detections"
    assert args == {}

    # The host pushes encoded batches as deliver payloads; they decode and reach
    # the handler in order.
    for i in range(3):
        batch = DetectionBatch(
            model_id="m", camera_id="uvc-0", frame_id=i, ts_ms=i,
            detections=[Detection(BoundingBox(float(i), 0, 1, 1), "weed", 0.5)],
        )
        await ipc.deliver_detection(
            {"batch": batch.to_msgpack(), "timestamp_ms": i}
        )

    assert [b.frame_id for b in seen] == [0, 1, 2]
    assert seen[1].detections[0].bbox.x == 1.0


async def test_subscribe_detections_filters_by_camera_id():
    ipc = _ipc({"vision.detection.subscribe"})
    client = VisionClient(ipc)
    seen: list[DetectionBatch] = []
    await client.subscribe_detections(lambda b: seen.append(b), camera_id="uvc-9")
    # The RPC argument carried the camera filter.
    _, args = ipc.requests[-1]
    assert args == {"camera_id": "uvc-9"}

    other = DetectionBatch(
        model_id="m", camera_id="uvc-0", frame_id=1, ts_ms=1, detections=[]
    )
    match = DetectionBatch(
        model_id="m", camera_id="uvc-9", frame_id=2, ts_ms=2, detections=[]
    )
    await ipc.deliver_detection({"batch": other.to_msgpack(), "timestamp_ms": 1})
    await ipc.deliver_detection({"batch": match.to_msgpack(), "timestamp_ms": 2})
    # Only the matching camera's batch reaches the handler.
    assert [b.camera_id for b in seen] == ["uvc-9"]


async def test_subscribe_detections_requests_embeddings_and_delivers_them():
    ipc = _ipc({"vision.detection.subscribe"})
    client = VisionClient(ipc)
    seen: list[DetectionBatch] = []
    await client.subscribe_detections(lambda b: seen.append(b), embeddings=True)
    # The opt-in rides in the RPC argument; without it the argument is absent.
    _, args = ipc.requests[-1]
    assert args == {"embeddings": True}

    batch = DetectionBatch(
        model_id="m", camera_id="uvc-0", frame_id=1, ts_ms=1,
        detections=[
            Detection(
                BoundingBox(0, 0, 4, 8), "person", 0.9,
                attributes={"embedding": [0.6, 0.8], "embedding_model": "histogram"},
            )
        ],
    )
    await ipc.deliver_detection({"batch": batch.to_msgpack(), "timestamp_ms": 1})
    attrs = seen[0].detections[0].attributes
    assert attrs is not None
    assert attrs["embedding_model"] == "histogram"
    assert attrs["embedding"] == pytest.approx([0.6, 0.8])


async def test_subscribe_detections_drops_a_malformed_batch():
    ipc = _ipc({"vision.detection.subscribe"})
    client = VisionClient(ipc)
    seen: list[DetectionBatch] = []
    await client.subscribe_detections(lambda b: seen.append(b))
    # A non-bytes batch and undecodable bytes are both dropped silently.
    await ipc.deliver_detection({"batch": None, "timestamp_ms": 1})
    await ipc.deliver_detection({"batch": b"\xff\xff not msgpack", "timestamp_ms": 2})
    assert seen == []


async def test_designate_track_sends_under_correct_cap():
    ipc = _ipc({"vision.track.designate"})
    ipc.set_response(
        "vision.designate_track",
        {"designated": True, "track_id": 5, "camera_id": "uvc-0"},
    )
    client = VisionClient(ipc)
    out = await client.designate_track(
        "uvc-0",
        BoundingBox(10.0, 20.0, 30.0, 40.0),
        class_label="person",
        confidence=0.8,
    )
    method, args = ipc.requests[-1]
    assert method == "vision.designate_track"
    assert args["camera_id"] == "uvc-0"
    assert args["bbox"] == {"x": 10.0, "y": 20.0, "width": 30.0, "height": 40.0}
    assert args["class_label"] == "person"
    assert args["confidence"] == 0.8
    assert out == {"designated": True, "track_id": 5, "camera_id": "uvc-0"}


async def test_a_continued_designation_says_so_on_the_wire_and_a_plain_one_does_not():
    ipc = _ipc({"vision.track.designate"})
    ipc.set_response("vision.designate_track", {"designated": True, "continued": True})
    client = VisionClient(ipc)
    box = BoundingBox(10.0, 20.0, 30.0, 40.0)
    await client.designate_track("main", box)
    assert "continue" not in ipc.requests[-1][1]
    out = await client.designate_track("main", box, continues=True)
    assert ipc.requests[-1][1]["continue"] is True
    assert out["continued"] is True


def test_a_crop_batch_names_the_window_it_covers():
    window = BoundingBox(100.0, 50.0, 320.0, 320.0)
    batch = DetectionBatch(
        model_id="m", camera_id="main", frame_id=1, ts_ms=5, crop_window=window
    )
    assert DetectionBatch.from_msgpack(batch.to_msgpack()).crop_window == window
    whole = DetectionBatch(model_id="m", camera_id="main", frame_id=1, ts_ms=5)
    assert "crop_window" not in whole.to_dict()
    assert DetectionBatch.from_msgpack(whole.to_msgpack()).crop_window is None


async def test_designate_track_denied_without_cap():
    client = VisionClient(_ipc(set()))
    with pytest.raises(CapabilityDenied):
        await client.designate_track("uvc-0", BoundingBox(0, 0, 1, 1))


async def test_request_detection_sends_the_hold_in_ms_under_the_designate_cap():
    ipc = _ipc({"vision.track.designate"})
    ipc.set_response(
        "vision.request_detection",
        {"camera_id": "belly", "detecting": True, "until_ms": 12_000},
    )
    client = VisionClient(ipc)
    out = await client.request_detection("belly", 6.0)
    method, args = ipc.requests[-1]
    assert method == "vision.request_detection"
    assert args == {"camera_id": "belly", "hold_ms": 6000}
    assert out == {"camera_id": "belly", "detecting": True, "until_ms": 12_000}
    # A zero hold releases.
    await client.request_detection("belly", 0)
    assert ipc.requests[-1][1]["hold_ms"] == 0


async def test_request_detection_refuses_a_hold_out_of_range():
    client = VisionClient(_ipc({"vision.track.designate"}))
    for bad in (-1.0, 60.5, float("nan")):
        with pytest.raises(ValueError):
            await client.request_detection("belly", bad)


async def test_request_detection_denied_without_cap():
    client = VisionClient(_ipc(set()))
    with pytest.raises(CapabilityDenied):
        await client.request_detection("belly", 6.0)


# ---------------------------------------------------------------------------
# Pose / odometry injection.
# ---------------------------------------------------------------------------


def test_pose_identity_builds_a_vision_position_estimate_frame():
    frame = Pose.identity(1_700_000_000_000).to_vision_position_estimate_frame()
    assert frame[0] == 0xFD  # MAVLink v2 magic.
    # comp id is the visual-odometry component.
    assert frame[6] == VIO_COMPONENT_ID
    # msg id 102 (VISION_POSITION_ESTIMATE), 3 LE bytes at offset 7..10.
    msg_id = int.from_bytes(frame[7:10], "little")
    assert msg_id == 102


def test_pose_quaternion_yaw_maps_to_euler_yaw():
    s = 1.0 / math.sqrt(2.0)  # 90 deg yaw about Z.
    pose = Pose(
        position=(1.0, 2.0, -3.0),
        orientation=(s, 0.0, 0.0, s),
        timestamp_us=42,
    )
    roll, pitch, yaw = pose.euler_rpy()
    assert abs(yaw - math.pi / 2.0) < 1e-5
    assert abs(roll) < 1e-5
    assert abs(pitch) < 1e-5


def test_pose_covariance_unknown_marker_is_nan():
    field = Pose.identity(1).covariance_field()
    assert len(field) == POSE_COVARIANCE_LEN
    assert math.isnan(field[0])


def test_odometry_builds_an_odometry_frame():
    odo = Odometry(
        pose=Pose(
            position=(5.0, 6.0, 7.0),
            orientation=(1.0, 0.0, 0.0, 0.0),
            timestamp_us=99,
            covariance=tuple([0.1] * POSE_COVARIANCE_LEN),
        ),
        linear_velocity=(0.5, -0.5, 0.0),
        angular_velocity=(0.01, 0.02, 0.03),
    )
    frame = odo.to_odometry_frame()
    assert frame[0] == 0xFD
    assert frame[6] == VIO_COMPONENT_ID
    msg_id = int.from_bytes(frame[7:10], "little")
    assert msg_id == 331  # ODOMETRY


async def test_inject_pose_sends_over_mavlink_path_under_vio_component():
    ipc = _ipc({"mavlink.write"})
    client = VisionClient(ipc)
    await client.inject_pose(Pose.identity(123))
    sent_bytes, comp = ipc.sent_mavlink[-1]
    assert comp == VIO_COMPONENT_ID
    assert sent_bytes[0] == 0xFD


async def test_register_vio_component_uses_vio_kind():
    ipc = _ipc({"mavlink.component.vio"})
    client = VisionClient(ipc)
    await client.register_vio_component()
    assert ipc.registered_components[-1] == (VIO_COMPONENT_ID, "vio")
