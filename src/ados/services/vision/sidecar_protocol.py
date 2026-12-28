# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 Altnautica — ADOS Drone Agent
"""Wire codec for the NPU inference sidecars.

The Rust vision engine cannot host the proprietary Python-only inference
runtimes (rknn-toolkit-lite2 for RK3588/RK3582/RK3576, HailoRT for a Hailo-8
on a Pi AI HAT), so a small Python sidecar process owns the model and the
inference call.
The engine reaches it over a Unix domain socket with the same framing every
other ADOS IPC socket uses: a 4-byte big-endian unsigned length prefix followed
by a msgpack body (see the ``frame`` contract in the ``ados-protocol`` crate).

Six request operations cross the wire:

* ``load_model`` — open a model file and keep it resident, addressed by id.
  Loading an id that is already resident replaces it and releases the
  previous runtime.
* ``infer`` — run a resident model against one raw frame, returning detections.
* ``dense`` — run a resident depth model against one raw frame, returning its
  per-pixel map (``width``, ``height``, ``data`` as little-endian float32).
* ``embed`` — run a resident re-id model against one crop, returning a vector.
* ``unload`` — release a resident model's runtime and forget the id.
* ``health`` — say whether the vendor runtime loads and finds its device. The
  process can be up and serving on a host where neither is true.

Detection responses use the exact field names of the ``Detection`` and
``BoundingBox`` shapes the Rust client deserializes (``bbox`` with
``x``/``y``/``width``/``height``, plus ``class_label``, ``confidence``,
``track_id``), so a response decoded here round-trips into the Rust contract
without a translation layer.
"""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from typing import Any

import msgpack

# 4-byte big-endian length prefix, identical to the MAVLink and plugin sockets.
HEADER_SIZE = 4

# A raw RGB24 frame at 1280x720 is ~2.7 MiB; add msgpack overhead and round up.
# Frames larger than this should travel through the shared-memory ring instead
# of inline in a request, so this cap doubles as a misuse guard.
MAX_FRAME_BYTES = 8 * 1024 * 1024

# Request operations.
OP_LOAD_MODEL = "load_model"
OP_INFER = "infer"
OP_DENSE = "dense"
OP_EMBED = "embed"
OP_UNLOAD = "unload"
OP_HEALTH = "health"

# Response statuses.
STATUS_OK = "ok"
STATUS_ERROR = "error"


class ProtocolError(Exception):
    """Raised on a malformed length prefix, an oversized frame, or a body that
    is not a msgpack mapping."""


@dataclass
class LoadModelRequest:
    """Ask the sidecar to load a model file and keep it resident under
    ``model_id``. ``format`` is the input pixel format the model expects, one of
    the lowercase :class:`ados_protocol::framebus::FrameFormat` names
    (``rgb24``, ``nv12``, ``yuv420p``)."""

    model_id: str
    path: str
    input_w: int
    input_h: int
    format: str
    # Class labels in output-index order. Carried so the sidecar can label
    # detections even when the caller (not the model file) owns the labels.
    class_labels: list[str] = field(default_factory=list)
    # Output-head layout for decoding: "yolov8" (the transposed [1, 4+nc,
    # anchors] head with per-class scores and no objectness, the ultralytics
    # v8/v11 export), "yolov5" (the legacy [1, anchors, 5+nc] head with an
    # objectness column) or "yolox" (one undecoded [1, 5+nc, H, W] grid per
    # stride). Defaults to yolov8; a request that predates this field decodes
    # as yolov8.
    head: str = "yolov8"

    def to_dict(self) -> dict[str, Any]:
        return {
            "op": OP_LOAD_MODEL,
            "model_id": self.model_id,
            "path": self.path,
            "input_w": self.input_w,
            "input_h": self.input_h,
            "format": self.format,
            "class_labels": self.class_labels,
            "head": self.head,
        }

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> LoadModelRequest:
        return cls(
            model_id=str(raw["model_id"]),
            path=str(raw["path"]),
            input_w=int(raw["input_w"]),
            input_h=int(raw["input_h"]),
            format=str(raw["format"]),
            class_labels=[str(c) for c in (raw.get("class_labels") or [])],
            head=str(raw.get("head") or "yolov8"),
        )


@dataclass
class InferRequest:
    """Ask the sidecar to run a resident model against one raw frame.

    ``frame`` is the raw pixel buffer in ``format`` at ``width`` x ``height``.
    """

    model_id: str
    frame: bytes
    width: int
    height: int
    format: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "op": OP_INFER,
            "model_id": self.model_id,
            "frame": self.frame,
            "width": self.width,
            "height": self.height,
            "format": self.format,
        }

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> InferRequest:
        frame = raw.get("frame", b"")
        if isinstance(frame, (bytearray, memoryview)):
            frame = bytes(frame)
        elif not isinstance(frame, bytes):
            raise ProtocolError("infer.frame must be raw bytes")
        return cls(
            model_id=str(raw["model_id"]),
            frame=frame,
            width=int(raw["width"]),
            height=int(raw["height"]),
            format=str(raw["format"]),
        )


@dataclass
class DenseRequest(InferRequest):
    """Ask the sidecar to run a resident depth model against one raw frame and
    return its dense per-pixel output (same fields as :class:`InferRequest`)."""

    def to_dict(self) -> dict[str, Any]:
        return {**super().to_dict(), "op": OP_DENSE}


@dataclass
class EmbedRequest:
    """Ask the sidecar to run a resident re-id model against one cropped box and
    return its appearance embedding.

    ``crop`` is the raw pixel buffer of the box, already cropped + resized to the
    model's input (``crop_w`` x ``crop_h``) in ``format`` (the engine does the
    crop so the ONNX and RKNN paths consume identical bytes). The reply carries a
    flat ``embedding`` list of floats; the engine L2-normalizes it.
    """

    model_id: str
    crop: bytes
    crop_w: int
    crop_h: int
    format: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "op": OP_EMBED,
            "model_id": self.model_id,
            "crop": self.crop,
            "crop_w": self.crop_w,
            "crop_h": self.crop_h,
            "format": self.format,
        }

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> EmbedRequest:
        crop = raw.get("crop", b"")
        if isinstance(crop, (bytearray, memoryview)):
            crop = bytes(crop)
        elif not isinstance(crop, bytes):
            raise ProtocolError("embed.crop must be raw bytes")
        return cls(
            model_id=str(raw["model_id"]),
            crop=crop,
            crop_w=int(raw["crop_w"]),
            crop_h=int(raw["crop_h"]),
            format=str(raw["format"]),
        )


@dataclass
class UnloadRequest:
    """Ask the sidecar to release a resident model's runtime and forget the id.
    Unloading an id that is not resident is not an error."""

    model_id: str

    def to_dict(self) -> dict[str, Any]:
        return {"op": OP_UNLOAD, "model_id": self.model_id}

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> UnloadRequest:
        return cls(model_id=str(raw["model_id"]))


@dataclass
class HealthRequest:
    """Ask the sidecar whether it can run inference: an ``ok`` reply, or an
    ``error`` reply naming what is missing."""

    def to_dict(self) -> dict[str, Any]:
        return {"op": OP_HEALTH}


def parse_request(
    raw: dict[str, Any],
) -> (
    LoadModelRequest | InferRequest | DenseRequest | EmbedRequest | UnloadRequest | HealthRequest
):
    """Dispatch a decoded request mapping to its typed form by ``op``."""
    op = raw.get("op")
    if op == OP_LOAD_MODEL:
        return LoadModelRequest.from_dict(raw)
    if op == OP_INFER:
        return InferRequest.from_dict(raw)
    if op == OP_DENSE:
        base = InferRequest.from_dict(raw)
        return DenseRequest(
            model_id=base.model_id,
            frame=base.frame,
            width=base.width,
            height=base.height,
            format=base.format,
        )
    if op == OP_EMBED:
        return EmbedRequest.from_dict(raw)
    if op == OP_UNLOAD:
        return UnloadRequest.from_dict(raw)
    if op == OP_HEALTH:
        return HealthRequest()
    raise ProtocolError(f"unknown request op: {op!r}")


def release_runtime(handle: Any, log: Any, **context: Any) -> None:
    """Release a vendor runtime handle that exposes ``release()``.

    A release failure is logged, never raised: the handle is being dropped
    either way, and a failing release must not fail the request that replaced
    or unloaded it.
    """
    release = getattr(handle, "release", None)
    if not callable(release):
        return
    try:
        release()
    except Exception as exc:  # vendor runtime: any failure is non-fatal here
        log.warning("sidecar_runtime_release_failed", error=str(exc), **context)


def detection_dict(
    *,
    x: float,
    y: float,
    width: float,
    height: float,
    class_label: str,
    confidence: float,
    track_id: int | None = None,
    assoc_confidence: float | None = None,
    lock_state: str | None = None,
) -> dict[str, Any]:
    """Build one detection mapping in the Rust ``Detection`` shape.

    The ``bbox`` is pixel-space, origin top-left, in the frame's own
    resolution, matching ``ados_protocol::framebus::BoundingBox``.

    ``assoc_confidence`` (0..1) and ``lock_state`` (``"locked"`` |
    ``"uncertain"`` | ``"lost"``) are optional and default-absent so a sidecar
    that does not score association round-trips with readers that predate them.
    """
    return {
        "bbox": {
            "x": float(x),
            "y": float(y),
            "width": float(width),
            "height": float(height),
        },
        "class_label": class_label,
        "confidence": float(confidence),
        "track_id": track_id,
        "assoc_confidence": (
            float(assoc_confidence) if assoc_confidence is not None else None
        ),
        "lock_state": lock_state,
    }


def ok_response(detections: list[dict[str, Any]] | None = None, **extra: Any) -> dict[str, Any]:
    """Build an ``ok`` response, defaulting ``detections`` to an empty list."""
    resp: dict[str, Any] = {"status": STATUS_OK, "detections": detections or []}
    resp.update(extra)
    return resp


def embedding_response(embedding: list[float], **extra: Any) -> dict[str, Any]:
    """Build an ``ok`` response carrying a flat re-id ``embedding`` (the engine
    L2-normalizes it)."""
    resp: dict[str, Any] = {"status": STATUS_OK, "embedding": [float(x) for x in embedding]}
    resp.update(extra)
    return resp


def dense_response(width: int, height: int, data: bytes, **extra: Any) -> dict[str, Any]:
    """Build an ``ok`` response carrying a dense map: ``width`` x ``height``
    little-endian float32 values, row-major, as raw bytes."""
    if len(data) != width * height * 4:
        raise ValueError(f"dense data is {len(data)} bytes, not {width}x{height} float32")
    resp: dict[str, Any] = {
        "status": STATUS_OK,
        "width": int(width),
        "height": int(height),
        "data": bytes(data),
    }
    resp.update(extra)
    return resp



def error_response(message: str, **extra: Any) -> dict[str, Any]:
    """Build an ``error`` response carrying a human-readable ``error`` string.

    The engine treats any ``error`` status as a reason to fall back (for
    example, to a Rust-side ONNX Runtime path) rather than a fatal condition.
    """
    resp: dict[str, Any] = {"status": STATUS_ERROR, "error": message}
    resp.update(extra)
    return resp


# ---------------------------------------------------------------------------
# Frame codec
# ---------------------------------------------------------------------------


def encode_message(payload: dict[str, Any]) -> bytes:
    """Encode a request or response mapping as a length-prefixed msgpack frame.

    ``use_bin_type=True`` keeps Python ``bytes`` distinct from ``str`` on the
    wire, which is what the Rust ``rmp_serde`` decoder expects for the raw
    ``frame`` field.
    """
    body: bytes = msgpack.packb(payload, use_bin_type=True)
    if len(body) > MAX_FRAME_BYTES:
        raise ProtocolError(
            f"message body {len(body)} bytes exceeds cap {MAX_FRAME_BYTES}"
        )
    return len(body).to_bytes(HEADER_SIZE, "big") + body


def decode_message(body: bytes) -> dict[str, Any]:
    """Decode a msgpack frame body into a mapping."""
    raw = msgpack.unpackb(body, raw=False)
    if not isinstance(raw, dict):
        raise ProtocolError(f"frame body is not a mapping: {type(raw).__name__}")
    return raw


async def read_message(reader: asyncio.StreamReader) -> dict[str, Any] | None:
    """Read one length-prefixed msgpack frame from a stream.

    Returns ``None`` on a clean EOF before any header byte arrives (the peer
    closed between messages). Raises :class:`ProtocolError` on a truncated or
    oversized frame.
    """
    header = await _read_exact(reader, HEADER_SIZE)
    if header is None:
        return None
    length = int.from_bytes(header, "big")
    if length == 0:
        raise ProtocolError("frame length is zero")
    if length > MAX_FRAME_BYTES:
        raise ProtocolError(f"frame length {length} exceeds cap {MAX_FRAME_BYTES}")
    body = await _read_exact(reader, length)
    if body is None:
        raise ProtocolError("connection closed mid-frame")
    return decode_message(body)


async def write_message(writer: asyncio.StreamWriter, payload: dict[str, Any]) -> None:
    """Encode and flush one message to a stream."""
    writer.write(encode_message(payload))
    await writer.drain()


async def _read_exact(reader: asyncio.StreamReader, n: int) -> bytes | None:
    """Read exactly ``n`` bytes, or ``None`` on EOF before the first byte."""
    buf = b""
    while len(buf) < n:
        chunk = await reader.read(n - len(buf))
        if not chunk:
            return None if not buf else None
        buf += chunk
    return buf
