# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 Altnautica — ADOS Drone Agent
"""HailoRT inference sidecar for compiled ``.hef`` models (Raspberry Pi + AI HAT).

Mirror of the RKNN sidecar for a Hailo accelerator on a Raspberry Pi AI HAT.
The ``hailo_platform`` (HailoRT) runtime is board software tied to the Hailo
PCIe device, so the Rust vision engine reaches this Python process over
``/run/ados/vision-hailo.sock`` and speaks the same
:mod:`ados.services.vision.sidecar_protocol` request/response shape. Detections
come back already in the Rust ``Detection`` field layout.

A ``.hef`` is compiled with one of two outputs, and the file's own output
metadata says which:

* raw head tensors, decoded by the :func:`decode_yolo_detections` the RKNN
  sidecar uses, so a model exported to ``.rknn`` and ``.hef`` produces
  identical boxes;
* HailoRT's built-in non-maximum suppression, one box list per class, read by
  :func:`decode_hailo_nms`. The score and overlap limits compiled into the file
  apply before this sidecar's own.

The input size is the file's own too. The class names are not in the file: they
arrive in the load request, as for every other backend.

A model is configured once, when it is loaded, and its output buffers are kept
and reused for every frame. HailoRT shuts its pipeline down on a failed or
timed-out run, so such a model is released at once; the next request answers
"not loaded" and the engine loads it afresh.

``hailo_platform`` is imported lazily inside :class:`HailoBackend`. On a host
without the runtime, ``load_model`` and ``health`` return an ``error`` response
and the sidecar stays up.

Run as ``python -m ados.services.vision.hailo_sidecar``.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import signal
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from ados.core.logging import get_logger
from ados.services.vision import sidecar_protocol as proto
from ados.services.vision.rknn_sidecar import (
    DEFAULT_CONF_THRESHOLD,
    DEFAULT_NMS_IOU,
)
from ados.services.vision.sidecar_server import SidecarServer
from ados.services.vision.yolo_decode import (
    HeadShapeError,
    Letterbox,
    decode_hailo_nms,
    decode_yolo_detections,
    letterbox_rgb24_nhwc,
)

log = get_logger("vision-hailo")

DEFAULT_SOCKET = "/run/ados/vision-hailo.sock"

# The longest one frame may take on the device. Below the server's own
# RUN_DEADLINE_S, so a slow run is an error reply and not a process restart.
RUN_TIMEOUT_MS = 1000


@dataclass
class _LoadedHef:
    """A configured ``.hef``, the buffers bound to it, and the metadata needed to
    label and scale its detections back onto the source frame."""

    configured: Any
    bindings: Any
    output_names: list[str]
    # The single output is HailoRT's by-class NMS list, not a raw head.
    nms: bool
    input_w: int
    input_h: int
    class_labels: list[str]
    head: str = "yolov8"


class HailoBackend:
    """Loads compiled ``.hef`` files with HailoRT and runs inference.

    The ``hailo_platform`` import is deferred to first use. A missing runtime
    surfaces as an error response rather than a crash, so the sidecar keeps
    serving.
    """

    def __init__(
        self,
        conf_threshold: float = DEFAULT_CONF_THRESHOLD,
        nms_iou: float = DEFAULT_NMS_IOU,
    ) -> None:
        self._models: dict[str, _LoadedHef] = {}
        self._vdevice: Any = None
        self._conf_threshold = conf_threshold
        self._nms_iou = nms_iou

    @staticmethod
    def _import_runtime() -> Any:
        """Import the ``hailo_platform`` module, or raise a clear error."""
        try:
            import hailo_platform  # type: ignore[import-not-found]
        except ImportError as exc:
            raise RuntimeError(
                f"hailo_platform (HailoRT) cannot be imported; Hailo inference is "
                f"unavailable on this host: {exc}"
            ) from exc
        return hailo_platform

    def health(self) -> dict[str, Any]:
        """Whether HailoRT imports and lists a device."""
        try:
            devices = self._import_runtime().Device.scan()
        except Exception as exc:  # vendor runtime: any failure means not ready
            return proto.error_response(str(exc))
        if not devices:
            return proto.error_response("HailoRT finds no Hailo device")
        return proto.ok_response()

    def load_model(self, req: proto.LoadModelRequest) -> dict[str, Any]:
        path = Path(req.path)
        if not path.is_file():
            return proto.error_response(f"hef file not found: {req.path}")
        if path.suffix.lower() != ".hef":
            return proto.error_response(
                f"hailo backend expects a compiled .hef, got {path.suffix or 'no suffix'}: {req.path}"
            )
        if req.format != "rgb24":
            return proto.error_response(f"hailo models take rgb24 frames, got {req.format}")

        try:
            import numpy as np  # lazy: only needed on the real infer path

            hpf = self._import_runtime()
        except (ImportError, RuntimeError) as exc:
            return proto.error_response(str(exc))

        try:
            if self._vdevice is None:
                params = hpf.VDevice.create_params()
                # The scheduler lets several models (the detector and its crop
                # model) share the one device.
                params.scheduling_algorithm = hpf.HailoSchedulingAlgorithm.ROUND_ROBIN
                self._vdevice = hpf.VDevice(params)
            loaded = self._configure(np, hpf, req)
        except Exception as exc:  # vendor runtime: any failure is a refused load
            log.error("hailo_load_failed", model=req.model_id, error=str(exc))
            # A device opened for this load alone is released, not left
            # holding the accelerator with no model on it.
            self._release_idle_vdevice()
            return proto.error_response(f"hailo load error: {exc}")

        # A reload of a resident id replaces it: the new model is configured, so
        # the old one is released rather than leaked on the device.
        previous = self._models.get(req.model_id)
        self._models[req.model_id] = loaded
        if previous is not None:
            self._shut_down(previous.configured, req.model_id)
        log.info(
            "hailo_model_loaded",
            model=req.model_id,
            path=req.path,
            input=f"{loaded.input_w}x{loaded.input_h}",
            nms=loaded.nms,
        )
        return proto.ok_response()

    def _configure(self, np: Any, hpf: Any, req: proto.LoadModelRequest) -> _LoadedHef:
        """Configure the ``.hef`` on the open device and bind its output buffers.
        Raises :class:`ValueError` for a model this sidecar cannot feed or read."""
        infer_model = self._vdevice.create_infer_model(req.path)
        if len(infer_model.input_names) != 1:
            raise ValueError(f"the model has {len(infer_model.input_names)} inputs, expected one")
        shape = tuple(infer_model.input().shape)
        if len(shape) != 3 or shape[2] != 3:
            raise ValueError(f"the model input has shape {shape}, expected (height, width, 3)")
        input_h, input_w = int(shape[0]), int(shape[1])
        if (input_w, input_h) != (req.input_w, req.input_h):
            log.warning(
                "hailo_input_size_from_file",
                model=req.model_id,
                configured=f"{req.input_w}x{req.input_h}",
                file=f"{input_w}x{input_h}",
            )

        outputs = list(infer_model.outputs)
        nms = any(out.is_nms for out in outputs)
        if nms:
            if len(outputs) != 1:
                raise ValueError(f"the model has an NMS output among {len(outputs)} outputs")
            order = outputs[0].format.order
            by_class = [hpf.FormatOrder.HAILO_NMS_BY_CLASS]
            # Older HailoRT 4.x releases also have the by-class order as HAILO_NMS.
            if hasattr(hpf.FormatOrder, "HAILO_NMS"):
                by_class.append(hpf.FormatOrder.HAILO_NMS)
            if order not in by_class:
                raise ValueError(f"the model's NMS output order {order} is not by class")

        infer_model.input().set_format_type(hpf.FormatType.UINT8)
        for out in outputs:
            out.set_format_type(hpf.FormatType.FLOAT32)
        # Read after the format is set: an NMS output's size depends on it.
        buffers = {
            out.name: np.empty(tuple(out.shape), dtype=np.float32) for out in infer_model.outputs
        }
        configured = infer_model.configure()
        try:
            bindings = configured.create_bindings(output_buffers=buffers)
        except Exception:
            self._shut_down(configured, req.model_id)
            raise
        return _LoadedHef(
            configured=configured,
            bindings=bindings,
            output_names=list(buffers),
            nms=nms,
            input_w=input_w,
            input_h=input_h,
            class_labels=req.class_labels,
            head=req.head,
        )

    @staticmethod
    def _shut_down(configured: Any, model_id: str) -> None:
        """Shut a configured model down. A failure is logged, never raised: the
        model is being dropped either way."""
        try:
            configured.shutdown()
        except Exception as exc:  # vendor runtime: any failure is non-fatal here
            log.warning("hailo_model_shutdown_failed", model=model_id, error=str(exc))

    def _drop(self, model_id: str) -> None:
        """Release a resident model, and the device with the last one."""
        loaded = self._models.pop(model_id, None)
        if loaded is not None:
            self._shut_down(loaded.configured, model_id)
        # The binding keeps the device's resources alive until it is gone.
        del loaded
        self._release_idle_vdevice()

    def unload(self, req: proto.UnloadRequest) -> dict[str, Any]:
        resident = req.model_id in self._models
        if resident:
            self._drop(req.model_id)
            log.info("hailo_model_unloaded", model=req.model_id)
        return proto.ok_response(unloaded=resident)

    def close(self) -> None:
        for model_id in list(self._models):
            self._drop(model_id)

    def _release_idle_vdevice(self) -> None:
        """Release the virtual device once no model is resident on it."""
        if self._vdevice is not None and not self._models:
            proto.release_runtime(self._vdevice, log)
            self._vdevice = None

    def infer(self, req: proto.InferRequest) -> dict[str, Any]:
        loaded = self._models.get(req.model_id)
        if loaded is None:
            return proto.error_response(f"model not loaded: {req.model_id}")
        if req.format != "rgb24":
            return proto.error_response(f"hailo models take rgb24 frames, got {req.format}")

        import numpy as np  # resident models exist only where numpy imported

        try:
            tensor, fit = self._frame_to_input(np, req, loaded)
        except ValueError as exc:
            return proto.error_response(str(exc))

        try:
            outputs = self._run_hef(loaded, tensor)
        except Exception as exc:  # vendor runtime: any failure ends this model
            log.error("hailo_infer_failed", model=req.model_id, error=str(exc))
            del loaded
            self._drop(req.model_id)
            return proto.error_response(f"hailo inference error: {exc or type(exc).__name__}")

        try:
            detections = self._postprocess(np, outputs, req, loaded, fit)
        except HeadShapeError as exc:
            log.error("hailo_output_misfit", model=req.model_id, error=str(exc))
            return proto.error_response(str(exc))
        return proto.ok_response(detections)

    def dense(self, req: proto.DenseRequest) -> dict[str, Any]:
        """Depth models are not compiled for the Hailo accelerator; the engine
        never configures one on this backend, and a stray request says so."""
        return proto.error_response(
            f"the hailo sidecar does not run depth models ({req.model_id})"
        )

    def embed(self, req: proto.EmbedRequest) -> dict[str, Any]:
        """Re-id models are not compiled for the Hailo accelerator."""
        return proto.error_response(
            f"the hailo sidecar does not run re-id models ({req.model_id})"
        )

    @staticmethod
    def _frame_to_input(
        np: Any, req: proto.InferRequest, loaded: _LoadedHef
    ) -> tuple[Any, Letterbox | None]:
        """The frame as the model's ``(height, width, 3)`` uint8 input, plus the
        letterbox it was fitted with (``None`` for a frame already that size).
        HailoRT binds the array's own memory and refuses a read-only one."""
        if (req.width, req.height) != (loaded.input_w, loaded.input_h):
            batch, fit = letterbox_rgb24_nhwc(
                np, req.frame, req.width, req.height, loaded.input_w, loaded.input_h
            )
            return batch[0], fit
        buf = np.frombuffer(req.frame, dtype=np.uint8)
        expected = req.width * req.height * 3
        if buf.size < expected:
            raise ValueError(f"rgb24 frame is {buf.size} bytes, expected {expected}")
        return buf[:expected].reshape((req.height, req.width, 3)).copy(), None

    @staticmethod
    def _run_hef(loaded: _LoadedHef, tensor: Any) -> list[Any]:
        """Run one input through the configured ``.hef``. The returned arrays (for
        an NMS output, the one per-class list) are views of the bound buffers:
        the next run overwrites them."""
        loaded.bindings.input().set_buffer(tensor)
        loaded.configured.run([loaded.bindings], RUN_TIMEOUT_MS)
        return [loaded.bindings.output(name).get_buffer() for name in loaded.output_names]

    def _postprocess(
        self,
        np: Any,
        outputs: list[Any],
        req: proto.InferRequest,
        loaded: _LoadedHef,
        fit: Letterbox | None,
    ) -> list[dict[str, Any]]:
        """This model's output as detections in source-frame pixels."""
        if loaded.nms:
            return decode_hailo_nms(
                np,
                outputs[0],
                frame_w=req.width,
                frame_h=req.height,
                input_w=loaded.input_w,
                input_h=loaded.input_h,
                class_labels=loaded.class_labels,
                conf_threshold=self._conf_threshold,
                nms_iou=self._nms_iou,
                fit=fit,
            )
        return decode_yolo_detections(
            np,
            outputs,
            frame_w=req.width,
            frame_h=req.height,
            input_w=loaded.input_w,
            input_h=loaded.input_h,
            class_labels=loaded.class_labels,
            head=loaded.head,
            conf_threshold=self._conf_threshold,
            nms_iou=self._nms_iou,
            fit=fit,
        )


async def serve(socket_path: str = DEFAULT_SOCKET) -> None:
    """Bind the Hailo sidecar socket and serve until cancelled."""
    backend = HailoBackend()
    server = SidecarServer(socket_path, backend, log)
    await server.serve_forever()


def _run() -> None:
    parser = argparse.ArgumentParser(description="ADOS Hailo inference sidecar")
    parser.add_argument("--socket", default=DEFAULT_SOCKET, help="Unix socket path")
    args = parser.parse_args()

    loop = asyncio.new_event_loop()
    asyncio.set_event_loop(loop)
    task = loop.create_task(serve(args.socket))

    for sig in (signal.SIGINT, signal.SIGTERM):
        with contextlib.suppress(NotImplementedError):
            loop.add_signal_handler(sig, task.cancel)

    try:
        loop.run_until_complete(task)
    except asyncio.CancelledError:
        pass
    finally:
        loop.close()


if __name__ == "__main__":
    _run()
