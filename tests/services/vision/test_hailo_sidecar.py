# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 Altnautica — ADOS Drone Agent
"""The Hailo sidecar against a stand-in for ``hailo_platform``.

The stand-in follows the HailoRT 4.x Python API (``VDevice``, ``InferModel``,
``ConfiguredInferModel``, ``Bindings``) closely enough to refuse what the real
one refuses: a read-only or non-contiguous buffer, a buffer of the wrong shape
or type, and a run on a model that was shut down.
"""

from __future__ import annotations

import sys
from types import SimpleNamespace

import pytest

np = pytest.importorskip("numpy", reason="requires the `vision` extra (numpy)")

from ados.services.vision import sidecar_protocol as proto  # noqa: E402
from ados.services.vision.hailo_sidecar import HailoBackend  # noqa: E402
from ados.services.vision.yolo_decode import (  # noqa: E402
    HeadShapeError,
    Letterbox,
    decode_hailo_nms,
)

LABELS = ["person", "car"]


class FakeHailo:
    """One fake runtime: what the ``.hef`` declares, and every call made."""

    def __init__(self, *, input_shape=(64, 64, 3), outputs=None, order="HAILO_NMS_BY_CLASS"):
        self.calls: list[str] = []
        self.input_shape = input_shape
        # name -> (shape, is_nms, what get_buffer answers after a run)
        self.outputs = outputs or {"nms": ((1002,), True, [[], []])}
        self.order = order
        self.run_error: Exception | None = None
        self.fed: list = []
        self.output_buffers: dict = {}
        self.input_type = None
        self.output_types: dict[str, str] = {}
        self.timeouts: list[int] = []
        self.devices = ["0001:01:00.0"]

    def module(self) -> SimpleNamespace:
        fake = self

        class Stream:
            def __init__(self, name, shape, is_nms):
                self.name, self.shape, self.is_nms = name, list(shape), is_nms
                self.format = SimpleNamespace(order=fake.order if is_nms else "NHWC")

            def set_format_type(self, kind):
                if self.name == "input":
                    fake.input_type = kind
                else:
                    fake.output_types[self.name] = kind

        class BoundStream:
            def __init__(self, name):
                self.name = name

            def set_buffer(self, buffer):
                assert buffer.flags.c_contiguous and buffer.flags.writeable
                if self.name == "input":
                    assert buffer.shape == tuple(fake.input_shape)
                    assert buffer.dtype == np.uint8
                    fake.fed.append(buffer)
                else:
                    assert buffer.shape == tuple(fake.outputs[self.name][0])
                    assert buffer.dtype == np.float32
                    fake.output_buffers[self.name] = buffer

            def get_buffer(self):
                return fake.outputs[self.name][2]

        class Bindings:
            def input(self):
                return BoundStream("input")

            def output(self, name):
                return BoundStream(name)

        class Configured:
            alive = True

            def create_bindings(self, output_buffers):
                fake.calls.append("create_bindings")
                bindings = Bindings()
                for name, buffer in output_buffers.items():
                    bindings.output(name).set_buffer(buffer)
                return bindings

            def run(self, bindings, timeout):
                assert self.alive and len(bindings) == 1
                fake.calls.append("run")
                fake.timeouts.append(timeout)
                if fake.run_error is not None:
                    raise fake.run_error

            def shutdown(self):
                fake.calls.append("shutdown")
                self.alive = False

        class InferModel:
            input_names = ["input"]
            outputs = [Stream(n, s, nms) for n, (s, nms, _) in fake.outputs.items()]

            def input(self):
                return Stream("input", fake.input_shape, False)

            def configure(self):
                fake.calls.append("configure")
                return Configured()

        class VDevice:
            def __init__(self, params):
                assert params.scheduling_algorithm == "ROUND_ROBIN"
                fake.calls.append("open")

            @staticmethod
            def create_params():
                return SimpleNamespace(scheduling_algorithm=None)

            def create_infer_model(self, path):
                fake.calls.append("create_infer_model")
                return InferModel()

            def release(self):
                fake.calls.append("release")

        return SimpleNamespace(
            VDevice=VDevice,
            Device=SimpleNamespace(scan=lambda: self.devices),
            FormatType=SimpleNamespace(UINT8="UINT8", FLOAT32="FLOAT32"),
            FormatOrder=SimpleNamespace(HAILO_NMS_BY_CLASS="HAILO_NMS_BY_CLASS"),
            HailoSchedulingAlgorithm=SimpleNamespace(ROUND_ROBIN="ROUND_ROBIN"),
        )


@pytest.fixture
def load(tmp_path, monkeypatch):
    """Load a ``.hef`` into a fresh backend on ``fake``; the backend and reply."""

    def _load(fake: FakeHailo, *, labels=LABELS, head="yolov8", backend=None, model_id="det"):
        monkeypatch.setitem(sys.modules, "hailo_platform", fake.module())
        hef = tmp_path / "model.hef"
        hef.write_bytes(b"hef")
        backend = backend or HailoBackend()
        reply = backend.load_model(
            proto.LoadModelRequest(model_id, str(hef), 640, 640, "rgb24", labels, head)
        )
        return backend, reply

    return _load


def _infer(backend, width=64, height=64, frame=None):
    frame = bytes(width * height * 3) if frame is None else frame
    return backend.infer(proto.InferRequest("det", frame, width, height, "rgb24"))


def _box(det):
    b = det["bbox"]
    return (b["x"], b["y"], b["width"], b["height"])


def test_a_model_is_configured_once_and_every_frame_reuses_its_buffers(load):
    fake = FakeHailo()
    backend, reply = load(fake)
    assert reply["status"] == proto.STATUS_OK
    assert (fake.input_type, fake.output_types) == ("UINT8", {"nms": "FLOAT32"})
    bound = fake.output_buffers["nms"]

    for _ in range(3):
        assert _infer(backend)["status"] == proto.STATUS_OK
    setup = ["open", "create_infer_model", "configure", "create_bindings"]
    assert fake.calls == [*setup, "run", "run", "run"]
    assert fake.output_buffers["nms"] is bound
    assert fake.timeouts == [1000, 1000, 1000]

    assert backend.unload(proto.UnloadRequest("det"))["unloaded"] is True
    assert fake.calls[-2:] == ["shutdown", "release"]
    assert backend.unload(proto.UnloadRequest("det"))["unloaded"] is False


def test_the_device_is_released_only_with_the_last_model(load):
    fake = FakeHailo()
    backend, _ = load(fake)
    load(fake, backend=backend, model_id="det.crop")
    assert fake.calls.count("open") == 1
    backend.unload(proto.UnloadRequest("det"))
    assert "release" not in fake.calls
    backend.close()
    assert fake.calls[-2:] == ["shutdown", "release"]


def test_reloading_an_id_shuts_the_previous_model_down(load):
    fake = FakeHailo()
    backend, _ = load(fake)
    load(fake, backend=backend)
    assert fake.calls.count("configure") == 2
    assert fake.calls.count("shutdown") == 1
    assert _infer(backend)["status"] == proto.STATUS_OK


def test_a_timed_out_run_is_an_error_and_the_model_loads_afresh(load):
    fake = FakeHailo()
    backend, _ = load(fake)
    fake.run_error = TimeoutError("job did not finish")
    reply = _infer(backend)
    assert reply["status"] == proto.STATUS_ERROR and "did not finish" in reply["error"]
    assert fake.calls[-2:] == ["shutdown", "release"]
    # The engine loads the model again on this answer.
    assert "not loaded" in _infer(backend)["error"]
    fake.run_error = None
    load(fake, backend=backend)
    assert _infer(backend)["status"] == proto.STATUS_OK


def test_the_frame_is_letterboxed_into_the_size_the_file_states(load):
    # A 128x64 frame in a 64x64 input: scale 0.5, 16 rows of padding above.
    fake = FakeHailo(
        outputs={"nms": ((1002,), True, [np.empty((0, 5)), [[0.375, 0.25, 0.625, 0.5, 0.9]]])}
    )
    backend, _ = load(fake)
    reply = _infer(backend, 128, 64, bytes([200]) * (128 * 64 * 3))
    fed = fake.fed[0]
    assert fed.shape == (64, 64, 3)
    assert (fed[:16] == 114).all() and (fed[48:] == 114).all() and (fed[16:48] == 200).all()
    # Input box x 16..32, y 24..40 -> frame x 32..64, y (24-16)/0.5=16..48.
    (det,) = reply["detections"]
    assert det["class_label"] == "car"
    assert _box(det) == pytest.approx((32.0, 16.0, 32.0, 32.0))
    assert det["confidence"] == pytest.approx(0.9)


def test_a_raw_head_goes_through_the_shared_decoder(load):
    # One anchor of a yolov8 head, as HailoRT hands it over: (1, anchors, 4+nc).
    head = np.zeros((1, 8, 6), dtype=np.float32)
    head[0, 3] = [32.0, 32.0, 16.0, 8.0, 0.8, 0.1]
    fake = FakeHailo(outputs={"head": ((1, 8, 6), False, head)})
    backend, reply = load(fake)
    assert reply["status"] == proto.STATUS_OK
    (det,) = _infer(backend, 128, 64)["detections"]
    # Input box x 24..40, y 28..36 -> frame x 48..80, y 24..40.
    assert (det["class_label"], _box(det)) == ("person", pytest.approx((48.0, 24.0, 32.0, 16.0)))


@pytest.mark.parametrize(
    "answer",
    [
        [[[0.1, 0.1, 0.2, 0.9]], []],  # four columns
        [[]],  # one class for two labels
        np.zeros(4),  # not a per-class list
        [[["a", "b", "c", "d", "e"]], []],
        [[[0.1, 0.1, float("nan"), 0.2, 0.9]], []],
    ],
)
def test_a_malformed_output_is_an_error_and_the_sidecar_goes_on(load, answer):
    fake = FakeHailo(outputs={"nms": ((1002,), True, answer)})
    backend, _ = load(fake)
    assert _infer(backend)["status"] == proto.STATUS_ERROR
    fake.outputs["nms"] = ((1002,), True, [[], []])
    assert _infer(backend) == proto.ok_response()


def test_a_model_it_cannot_read_is_refused_and_the_device_released(load):
    for fake, reason in [
        (FakeHailo(order="HAILO_NMS_BY_SCORE"), "not by class"),
        (FakeHailo(input_shape=(64, 64, 1)), "input has shape"),
        (
            FakeHailo(outputs={"nms": ((1002,), True, []), "mask": ((8, 8, 1), False, None)}),
            "among 2 outputs",
        ),
    ]:
        _, reply = load(fake)
        assert reply["status"] == proto.STATUS_ERROR and reason in reply["error"]
        assert "configure" not in fake.calls
        assert fake.calls[-1] == "release"


def test_a_short_or_foreign_frame_never_reaches_the_device(load):
    fake = FakeHailo()
    backend, _ = load(fake)
    assert "expected" in _infer(backend, frame=b"\x00")["error"]
    foreign = backend.infer(proto.InferRequest("det", bytes(64 * 96), 64, 64, "nv12"))
    assert "rgb24" in foreign["error"]
    assert "run" not in fake.calls


def test_health_needs_the_runtime_and_a_device(load, monkeypatch):
    fake = FakeHailo()
    backend, _ = load(fake)
    assert backend.health()["status"] == proto.STATUS_OK
    fake.devices.clear()
    assert "no Hailo device" in backend.health()["error"]
    monkeypatch.setitem(sys.modules, "hailo_platform", None)
    assert "cannot be imported" in backend.health()["error"]


def test_re_id_models_are_refused():
    reply = HailoBackend().embed(proto.EmbedRequest("reid", b"", 1, 1, "rgb24"))
    assert reply["status"] == proto.STATUS_ERROR


def _decode(per_class, **over):
    args = {
        "frame_w": 1280,
        "frame_h": 720,
        "input_w": 640,
        "input_h": 640,
        "class_labels": LABELS,
        "conf_threshold": 0.25,
        "nms_iou": 0.45,
    }
    return decode_hailo_nms(np, per_class, **{**args, **over})


def test_nms_rows_are_y_first_and_scale_to_the_frame():
    # Without a letterbox the frame was squeezed: x by 1280, y by 720.
    (det,) = _decode([[[0.1, 0.2, 0.5, 0.3, 0.8]], []])
    assert _box(det) == pytest.approx((256.0, 72.0, 128.0, 288.0))
    # Letterboxed at half scale with 140 rows of padding:
    # input x 128..192, y 192..320 -> frame x 256..384, y 104..360.
    (det,) = _decode([[[0.3, 0.2, 0.5, 0.3, 0.8]], []], fit=Letterbox(0.5, 0.0, 140.0))
    assert _box(det) == pytest.approx((256.0, 104.0, 128.0, 256.0))


def test_nms_drops_weak_boxes_and_the_same_object_under_a_second_class():
    same = [0.1, 0.1, 0.5, 0.5]
    dets = _decode([[[*same, 0.6], [0.7, 0.7, 0.9, 0.9, 0.2]], [[*same, 0.9]]])
    assert [(d["class_label"], round(d["confidence"], 2)) for d in dets] == [("car", 0.9)]


def test_nms_class_count_is_free_without_labels():
    (det,) = _decode([[], [], [[0.1, 0.1, 0.2, 0.2, 0.9]]], class_labels=[])
    assert det["class_label"] == "2"
    with pytest.raises(HeadShapeError):
        _decode([[], [], []])
