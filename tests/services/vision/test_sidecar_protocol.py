# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 Altnautica — ADOS Drone Agent
"""Round-trip tests for the inference sidecar wire codec and server.

Pure Python: no rknn-toolkit-lite2, hailo_platform, or numpy import is needed
to pass. Inference is mocked so the transport and the response shape are what
get exercised. The response field names are asserted to match the Rust
``ados_protocol::framebus`` ``Detection`` / ``BoundingBox`` contract exactly.
"""

from __future__ import annotations

import asyncio
import struct
import sys

import msgpack
import pytest

from ados.services.vision import sidecar_protocol as proto
from ados.services.vision.sidecar_protocol import InferRequest, LoadModelRequest
from ados.services.vision.sidecar_server import SidecarServer

# ---------------------------------------------------------------------------
# Request dataclass round-trips
# ---------------------------------------------------------------------------


def test_load_model_request_round_trip():
    req = LoadModelRequest(
        model_id="com.example.weeds",
        path="/opt/ados/models/vision/weeds.rknn",
        input_w=640,
        input_h=640,
        format="rgb24",
        class_labels=["weed", "crop"],
    )
    decoded = LoadModelRequest.from_dict(req.to_dict())
    assert decoded == req
    assert req.to_dict()["op"] == proto.OP_LOAD_MODEL


def test_infer_request_round_trip_preserves_raw_bytes():
    frame = bytes(range(256)) * 4  # 1024 raw bytes, distinct from a string
    req = InferRequest(
        model_id="com.example.weeds",
        frame=frame,
        width=640,
        height=480,
        format="rgb24",
    )
    raw = req.to_dict()
    assert raw["op"] == proto.OP_INFER
    decoded = InferRequest.from_dict(raw)
    assert decoded.frame == frame
    assert isinstance(decoded.frame, bytes)
    assert decoded == req


def test_parse_request_dispatches_by_op():
    load = proto.parse_request(
        LoadModelRequest("m", "/p.rknn", 1, 1, "nv12").to_dict()
    )
    assert isinstance(load, LoadModelRequest)
    infer = proto.parse_request(
        InferRequest("m", b"\x00", 2, 2, "nv12").to_dict()
    )
    assert isinstance(infer, InferRequest)


def test_parse_request_rejects_unknown_op():
    with pytest.raises(proto.ProtocolError):
        proto.parse_request({"op": "explode"})


def test_infer_request_rejects_non_bytes_frame():
    with pytest.raises(proto.ProtocolError):
        InferRequest.from_dict(
            {"model_id": "m", "frame": "not-bytes", "width": 1, "height": 1, "format": "rgb24"}
        )


def test_infer_request_accepts_bytearray_and_memoryview():
    payload = bytearray(b"\x01\x02\x03\x04")
    decoded = InferRequest.from_dict(
        {"model_id": "m", "frame": payload, "width": 1, "height": 1, "format": "rgb24"}
    )
    assert decoded.frame == bytes(payload)
    assert isinstance(decoded.frame, bytes)


# ---------------------------------------------------------------------------
# Detection response shape matches the Rust contract
# ---------------------------------------------------------------------------


def test_detection_dict_matches_rust_field_names():
    det = proto.detection_dict(
        x=10.0,
        y=20.0,
        width=30.0,
        height=40.0,
        class_label="person",
        confidence=0.91,
        track_id=7,
    )
    # BoundingBox fields, exactly as the Rust struct names them.
    assert set(det["bbox"].keys()) == {"x", "y", "width", "height"}
    # Detection fields, exactly as the Rust struct names them (the association
    # fields are default-absent on the wire but always present as keys).
    assert set(det.keys()) == {
        "bbox",
        "class_label",
        "confidence",
        "track_id",
        "assoc_confidence",
        "lock_state",
    }
    assert det["bbox"]["x"] == 10.0
    assert det["bbox"]["width"] == 30.0
    assert det["class_label"] == "person"
    assert det["confidence"] == pytest.approx(0.91)
    assert det["track_id"] == 7


def test_embed_request_round_trips_through_parse():
    req = proto.EmbedRequest(
        model_id="reid", crop=b"\x01\x02\x03", crop_w=256, crop_h=128, format="rgb24"
    )
    d = req.to_dict()
    assert d["op"] == proto.OP_EMBED
    parsed = proto.parse_request(d)
    assert isinstance(parsed, proto.EmbedRequest)
    assert parsed.model_id == "reid"
    assert parsed.crop == b"\x01\x02\x03"
    assert parsed.crop_w == 256
    assert parsed.crop_h == 128
    assert parsed.format == "rgb24"


def test_embed_request_rejects_a_non_bytes_crop():
    with pytest.raises(proto.ProtocolError):
        proto.EmbedRequest.from_dict(
            {"model_id": "r", "crop": "not-bytes", "crop_w": 256, "crop_h": 128, "format": "rgb24"}
        )


def test_embedding_response_shape():
    r = proto.embedding_response([1.0, 2.0, 3.0])
    assert r["status"] == proto.STATUS_OK
    assert r["embedding"] == [1.0, 2.0, 3.0]


def test_rknn_embed_unknown_model_is_an_error():
    from ados.services.vision.rknn_sidecar import RknnBackend

    backend = RknnBackend()
    resp = backend.embed(
        proto.EmbedRequest(
            model_id="missing", crop=b"x" * (256 * 128 * 3), crop_w=256, crop_h=128, format="rgb24"
        )
    )
    assert resp["status"] == proto.STATUS_ERROR


class _FakeRknnRuntime:
    """Stands in for RKNNLite: counts releases across every instance."""

    releases: list[_FakeRknnRuntime] = []
    init_code = 0

    def load_rknn(self, path: str) -> int:
        return 0

    def init_runtime(self) -> int:
        return type(self).init_code

    def release(self) -> None:
        type(self).releases.append(self)


def _fake_rknn_backend(monkeypatch, init_code: int = 0):
    from ados.services.vision.rknn_sidecar import RknnBackend

    class Runtime(_FakeRknnRuntime):
        releases: list[_FakeRknnRuntime] = []

    Runtime.init_code = init_code
    monkeypatch.setattr(RknnBackend, "_import_runtime", staticmethod(lambda: Runtime))
    return RknnBackend(), Runtime


def test_rknn_reloading_an_id_releases_the_previous_runtime(tmp_path, monkeypatch):
    model = tmp_path / "det.rknn"
    model.write_bytes(b"rknn")
    backend, runtime_cls = _fake_rknn_backend(monkeypatch)
    req = LoadModelRequest("det", str(model), 640, 640, "rgb24", ["person"])

    assert backend.load_model(req)["status"] == proto.STATUS_OK
    first = backend._models["det"].runtime
    assert runtime_cls.releases == []

    assert backend.load_model(req)["status"] == proto.STATUS_OK
    assert runtime_cls.releases == [first]
    assert backend._models["det"].runtime is not first


def test_rknn_failed_init_releases_the_new_runtime_and_keeps_the_old(tmp_path, monkeypatch):
    model = tmp_path / "det.rknn"
    model.write_bytes(b"rknn")
    backend, runtime_cls = _fake_rknn_backend(monkeypatch)
    req = LoadModelRequest("det", str(model), 640, 640, "rgb24", ["person"])
    assert backend.load_model(req)["status"] == proto.STATUS_OK
    resident = backend._models["det"].runtime

    runtime_cls.init_code = -1
    assert backend.load_model(req)["status"] == proto.STATUS_ERROR
    assert len(runtime_cls.releases) == 1
    assert runtime_cls.releases[0] is not resident
    assert backend._models["det"].runtime is resident


def test_rknn_unload_releases_the_runtime_and_forgets_the_id(tmp_path, monkeypatch):
    model = tmp_path / "det.rknn"
    model.write_bytes(b"rknn")
    backend, runtime_cls = _fake_rknn_backend(monkeypatch)
    backend.load_model(LoadModelRequest("det", str(model), 640, 640, "rgb24", []))
    resident = backend._models["det"].runtime

    resp = backend.unload(proto.UnloadRequest("det"))
    assert resp["status"] == proto.STATUS_OK and resp["unloaded"] is True
    assert runtime_cls.releases == [resident]
    infer = backend.infer(InferRequest("det", b"", 640, 640, "rgb24"))
    assert "not loaded" in infer["error"]
    # Unloading again is not an error and releases nothing more.
    assert backend.unload(proto.UnloadRequest("det"))["unloaded"] is False
    assert len(runtime_cls.releases) == 1


def test_unload_request_round_trips_through_parse():
    parsed = proto.parse_request(proto.UnloadRequest("det").to_dict())
    assert parsed == proto.UnloadRequest("det")


def test_hailo_sidecar_degrades_cleanly_without_the_runtime(tmp_path):
    """The Hailo sidecar builds and serves error responses on a host with no HailoRT / no device,
    so it is exercisable in CI without the NPU."""
    from ados.services.vision.hailo_sidecar import HailoBackend

    backend = HailoBackend()
    # a missing model file is a clean error, not a crash
    missing = backend.load_model(
        proto.LoadModelRequest("m", "/nope/model.hef", 640, 640, "rgb24", [], "yolov8")
    )
    assert missing["status"] == proto.STATUS_ERROR and "not found" in missing["error"]

    # a real file with the wrong suffix is rejected before any runtime import
    wrong = tmp_path / "model.onnx"
    wrong.write_bytes(b"not a hef")
    resp = backend.load_model(
        proto.LoadModelRequest("m", str(wrong), 640, 640, "rgb24", [], "yolov8")
    )
    assert resp["status"] == proto.STATUS_ERROR and ".hef" in resp["error"]

    # a real .hef with no HailoRT installed surfaces the missing-runtime error, still no crash
    hef = tmp_path / "model.hef"
    hef.write_bytes(b"stub")
    loaded = backend.load_model(
        proto.LoadModelRequest("m", str(hef), 640, 640, "rgb24", [], "yolov8")
    )
    assert loaded["status"] == proto.STATUS_ERROR  # HailoRT absent here → error, not exception

    # infer on an unloaded model is a clean error
    inf = backend.infer(proto.InferRequest("m", b"", 640, 640, "rgb24"))
    assert inf["status"] == proto.STATUS_ERROR
    assert "not loaded" in inf["error"]


def test_detection_dict_defaults_track_id_to_none():
    det = proto.detection_dict(
        x=0.0, y=0.0, width=1.0, height=1.0, class_label="x", confidence=0.5
    )
    assert det["track_id"] is None


def test_ok_response_defaults_detections_to_empty_list():
    resp = proto.ok_response()
    assert resp == {"status": proto.STATUS_OK, "detections": []}


def test_error_response_carries_message():
    resp = proto.error_response("model not loaded: m")
    assert resp["status"] == proto.STATUS_ERROR
    assert resp["error"] == "model not loaded: m"


# ---------------------------------------------------------------------------
# Frame codec
# ---------------------------------------------------------------------------


def test_encode_message_uses_four_byte_be_length_prefix():
    payload = {"op": proto.OP_INFER, "model_id": "m"}
    frame = proto.encode_message(payload)
    (length,) = struct.unpack("!I", frame[: proto.HEADER_SIZE])
    assert length == len(frame) - proto.HEADER_SIZE
    body = frame[proto.HEADER_SIZE :]
    assert msgpack.unpackb(body, raw=False) == payload


def test_encode_message_keeps_bytes_distinct_from_str():
    # use_bin_type=True must keep the raw frame as msgpack bin, not str, so the
    # Rust rmp_serde decoder reads it as the byte field it expects.
    frame = proto.encode_message(InferRequest("m", b"\xff\x00", 1, 1, "rgb24").to_dict())
    body = frame[proto.HEADER_SIZE :]
    decoded = msgpack.unpackb(body, raw=False)
    assert isinstance(decoded["frame"], bytes)
    assert decoded["frame"] == b"\xff\x00"


def test_decode_message_rejects_non_mapping():
    body = msgpack.packb([1, 2, 3], use_bin_type=True)
    with pytest.raises(proto.ProtocolError):
        proto.decode_message(body)


async def _pump(payload: dict) -> dict:
    """Round-trip one payload through write_message / read_message over a real
    in-process socket pair."""
    pair = await _connected_stream_pair()
    try:
        await proto.write_message(pair.writer, payload)
        return await proto.read_message(pair.reader)
    finally:
        await pair.close()


class _StreamPair:
    """A loopback link: bytes written to ``writer`` are read from ``reader``.

    Backed by a single ``socketpair`` so neither end is torn down by a server
    handler returning. Each raw socket is wrapped once; the unused half of each
    wrap is tracked only so it can be closed cleanly.
    """

    def __init__(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        extra_writer: asyncio.StreamWriter,
    ) -> None:
        self.reader = reader
        self.writer = writer
        self._extra_writer = extra_writer

    async def close(self) -> None:
        for w in (self.writer, self._extra_writer):
            w.close()
            try:
                await w.wait_closed()
            except (ConnectionResetError, BrokenPipeError, OSError):
                pass


async def _connected_stream_pair() -> _StreamPair:
    import socket

    s_left, s_right = socket.socketpair()
    # The reader end: wrap s_left, keep its reader, drop its writer.
    reader, drop_writer = await asyncio.open_unix_connection(sock=s_left)
    # The writer end: wrap s_right, keep its writer, drop its reader.
    _drop_reader, writer = await asyncio.open_unix_connection(sock=s_right)
    return _StreamPair(reader, writer, drop_writer)


@pytest.mark.posix
@pytest.mark.asyncio
async def test_stream_round_trip_load_request():
    req = LoadModelRequest("m", "/p.rknn", 320, 320, "rgb24", ["a", "b"]).to_dict()
    out = await _pump(req)
    assert LoadModelRequest.from_dict(out) == LoadModelRequest.from_dict(req)


@pytest.mark.posix
@pytest.mark.asyncio
async def test_stream_round_trip_infer_response_with_detections():
    resp = proto.ok_response(
        [
            proto.detection_dict(
                x=1.0, y=2.0, width=3.0, height=4.0,
                class_label="dog", confidence=0.8, track_id=3,
            )
        ]
    )
    out = await _pump(resp)
    assert out["status"] == proto.STATUS_OK
    det = out["detections"][0]
    assert det["bbox"] == {"x": 1.0, "y": 2.0, "width": 3.0, "height": 4.0}
    assert det["class_label"] == "dog"
    assert det["confidence"] == pytest.approx(0.8)
    assert det["track_id"] == 3


@pytest.mark.posix
@pytest.mark.asyncio
async def test_read_message_rejects_zero_length_frame():
    pair = await _connected_stream_pair()
    pair.writer.write((0).to_bytes(proto.HEADER_SIZE, "big"))
    await pair.writer.drain()
    with pytest.raises(proto.ProtocolError):
        await proto.read_message(pair.reader)
    await pair.close()


@pytest.mark.posix
@pytest.mark.asyncio
async def test_read_message_returns_none_on_clean_eof():
    pair = await _connected_stream_pair()
    pair.writer.close()
    try:
        await pair.writer.wait_closed()
    except (ConnectionResetError, BrokenPipeError, OSError):
        pass
    assert await proto.read_message(pair.reader) is None


# ---------------------------------------------------------------------------
# Server end-to-end with a mock backend (no model, no numpy)
# ---------------------------------------------------------------------------


class _MockBackend:
    """A backend that records calls and returns canned protocol responses."""

    def __init__(self) -> None:
        self.loaded: list[str] = []
        self.inferred: list[str] = []
        self.closed = 0

    def health(self) -> dict:
        return proto.error_response("no device")

    def close(self) -> None:
        self.closed += 1

    def load_model(self, req: LoadModelRequest) -> dict:
        self.loaded.append(req.model_id)
        return proto.ok_response()

    def infer(self, req: InferRequest) -> dict:
        self.inferred.append(req.model_id)
        # One canned detection so the wire shape is exercised end to end.
        return proto.ok_response(
            [
                proto.detection_dict(
                    x=5.0, y=6.0, width=7.0, height=8.0,
                    class_label="cone", confidence=0.77,
                )
            ]
        )


@pytest.mark.posix
@pytest.mark.asyncio
async def test_server_handles_load_then_infer(unix_socket_dir):
    sock_path = str(unix_socket_dir / "vision-mock.sock")
    backend = _MockBackend()
    server = SidecarServer(sock_path, backend, _SilentLog())
    serve_task = asyncio.create_task(server.serve_forever())

    # Wait for the socket to appear.
    for _ in range(200):
        if (unix_socket_dir / "vision-mock.sock").exists():
            break
        await asyncio.sleep(0.01)

    reader, writer = await asyncio.open_unix_connection(path=sock_path)

    await proto.write_message(
        writer, LoadModelRequest("m1", "/p.rknn", 320, 320, "rgb24", ["cone"]).to_dict()
    )
    load_resp = await proto.read_message(reader)
    assert load_resp["status"] == proto.STATUS_OK

    await proto.write_message(
        writer, InferRequest("m1", b"\x00\x01\x02", 320, 320, "rgb24").to_dict()
    )
    infer_resp = await proto.read_message(reader)
    assert infer_resp["status"] == proto.STATUS_OK
    assert infer_resp["detections"][0]["class_label"] == "cone"
    assert infer_resp["detections"][0]["bbox"]["width"] == 7.0

    await proto.write_message(writer, proto.HealthRequest().to_dict())
    health = await proto.read_message(reader)
    assert (health["status"], health["error"]) == (proto.STATUS_ERROR, "no device")

    assert backend.loaded == ["m1"]
    assert backend.inferred == ["m1"]
    assert backend.closed == 0

    writer.close()
    await writer.wait_closed()
    await _stop_server(serve_task)
    assert backend.closed == 1, "the runtime is released when the sidecar stops"


@pytest.mark.posix
@pytest.mark.asyncio
async def test_server_returns_error_for_unknown_op(unix_socket_dir):
    sock_path = str(unix_socket_dir / "vision-err.sock")
    server = SidecarServer(sock_path, _MockBackend(), _SilentLog())
    serve_task = asyncio.create_task(server.serve_forever())

    for _ in range(200):
        if (unix_socket_dir / "vision-err.sock").exists():
            break
        await asyncio.sleep(0.01)

    reader, writer = await asyncio.open_unix_connection(path=sock_path)
    await proto.write_message(writer, {"op": "explode", "model_id": "m"})
    resp = await proto.read_message(reader)
    assert resp["status"] == proto.STATUS_ERROR
    assert "explode" in resp["error"]

    writer.close()
    await writer.wait_closed()
    await _stop_server(serve_task)


_STUCK_SIDECAR = """
import asyncio, sys, time
from ados.services.vision import sidecar_protocol as proto
from ados.services.vision.sidecar_server import SidecarServer

class Log:
    def __getattr__(self, _):
        return lambda *a, **k: None

class Backend:
    def load_model(self, req):
        time.sleep(0.4)
        return proto.ok_response()
    def infer(self, req):
        time.sleep(60)

server = SidecarServer(sys.argv[1], Backend(), Log(), run_deadline_s=0.2, load_deadline_s=30)
asyncio.run(server.serve_forever())
"""


@pytest.mark.posix
@pytest.mark.asyncio
async def test_a_stuck_inference_ends_the_process_and_a_slow_load_does_not(unix_socket_dir):
    sock = unix_socket_dir / "vision-stuck.sock"
    proc = await asyncio.create_subprocess_exec(
        sys.executable, "-c", _STUCK_SIDECAR, str(sock), stderr=asyncio.subprocess.PIPE
    )
    try:
        for _ in range(1000):
            if sock.exists():
                break
            await asyncio.sleep(0.01)
        reader, writer = await asyncio.open_unix_connection(path=str(sock))
        load = LoadModelRequest("m", "/p.rknn", 320, 320, "rgb24")
        await proto.write_message(writer, load.to_dict())
        assert (await proto.read_message(reader))["status"] == proto.STATUS_OK
        infer = InferRequest("m", b"\x00", 1, 1, "rgb24")
        await proto.write_message(writer, infer.to_dict())
        _, err = await asyncio.wait_for(proc.communicate(), timeout=20)
    finally:
        if proc.returncode is None:
            proc.kill()
    assert proc.returncode == 1
    assert b"infer" in err, "the journal names the stuck call"


async def _stop_server(serve_task: asyncio.Task) -> None:
    """Cancel a serving task and wait for it to wind down.

    ``serve_forever`` handles cancellation gracefully (it unlinks the socket
    and returns), so the task may either finish normally or re-raise the
    cancellation; both are accepted here.
    """
    serve_task.cancel()
    try:
        await serve_task
    except asyncio.CancelledError:
        pass


class _SilentLog:
    """A no-op logger stand-in matching the structlog call surface used."""

    def info(self, *args, **kwargs) -> None: ...
    def warning(self, *args, **kwargs) -> None: ...
    def error(self, *args, **kwargs) -> None: ...


# ---------------------------------------------------------------------------
# Dense (depth) requests
# ---------------------------------------------------------------------------


def test_dense_request_round_trips_through_parse_as_its_own_type():
    req = proto.DenseRequest("depth", b"\x01\x02\x03", 1, 1, "rgb24")
    raw = req.to_dict()
    assert raw["op"] == proto.OP_DENSE
    decoded = proto.parse_request(raw)
    assert isinstance(decoded, proto.DenseRequest)
    assert (decoded.model_id, decoded.frame, decoded.width) == ("depth", b"\x01\x02\x03", 1)
    # A plain infer still parses as an infer, not a dense request.
    infer = proto.parse_request(InferRequest("m", b"\x00", 1, 1, "rgb24").to_dict())
    assert not isinstance(infer, proto.DenseRequest)


def test_dense_response_carries_little_endian_float32_and_checks_its_size():
    data = struct.pack("<4f", 0.5, 1.0, 1.5, 2.0)
    r = proto.dense_response(2, 2, data)
    assert (r["status"], r["width"], r["height"]) == (proto.STATUS_OK, 2, 2)
    assert struct.unpack("<4f", r["data"]) == (0.5, 1.0, 1.5, 2.0)
    with pytest.raises(ValueError):
        proto.dense_response(3, 2, data)


def test_the_server_routes_a_dense_request_to_the_backend_dense_call():
    seen: list[str] = []

    class Backend:
        def dense(self, req):
            seen.append(type(req).__name__)
            return proto.dense_response(1, 1, struct.pack("<f", 3.0))

        def infer(self, req):  # pragma: no cover - must not be reached
            seen.append("infer")
            return proto.ok_response()

    server = SidecarServer("/nonexistent", Backend(), _SilentLog())
    resp = asyncio.run(server._dispatch(proto.DenseRequest("d", b"", 1, 1, "rgb24").to_dict()))
    assert seen == ["DenseRequest"]
    assert resp["width"] == 1


def test_rknn_dense_unknown_model_is_an_error_and_hailo_refuses_depth():
    from ados.services.vision.hailo_sidecar import HailoBackend
    from ados.services.vision.rknn_sidecar import RknnBackend

    req = proto.DenseRequest("missing", b"\x00" * 12, 2, 2, "rgb24")
    assert RknnBackend().dense(req)["status"] == proto.STATUS_ERROR
    resp = HailoBackend().dense(req)
    assert resp["status"] == proto.STATUS_ERROR
    assert "depth" in resp["error"]


def test_rknn_dense_squeezes_the_frame_and_returns_the_map(tmp_path, monkeypatch):
    np = pytest.importorskip("numpy")
    model = tmp_path / "depth.rknn"
    model.write_bytes(b"rknn")
    backend, runtime_cls = _fake_rknn_backend(monkeypatch)
    fed: list[tuple[int, ...]] = []

    def inference(self, inputs):
        fed.append(inputs[0].shape)
        return [np.arange(16, dtype=np.float32).reshape(1, 4, 4)]

    monkeypatch.setattr(runtime_cls, "inference", inference, raising=False)
    backend.load_model(LoadModelRequest("depth", str(model), 4, 4, "rgb24", []))
    resp = backend.dense(proto.DenseRequest("depth", bytes(8 * 6 * 3), 8, 6, "rgb24"))
    assert resp["status"] == proto.STATUS_OK
    assert fed == [(1, 4, 4, 3)]
    assert (resp["width"], resp["height"]) == (4, 4)
    assert struct.unpack("<16f", resp["data"])[5] == 5.0
