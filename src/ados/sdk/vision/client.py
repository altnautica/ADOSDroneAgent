"""VisionClient: the ``ctx.vision`` facade."""

from __future__ import annotations

import inspect
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any

import msgpack

from ados.sdk.vision._constants import (
    DESIGNATE_TRACK,
    INFER,
    MAX_DETECTION_HOLD_S,
    PUBLISH_DETECTION,
    REGISTER_MODEL,
    REQUEST_DETECTION,
    SUBSCRIBE_DETECTIONS,
    SUBSCRIBE_FRAMES,
    VIO_COMPONENT_ID,
    VISION_FRAME_TOPIC,
)
from ados.sdk.vision._ring import (
    _decode_descriptor,
    _decode_infer_reply,
    _RingResolver,
)
from ados.sdk.vision.detections import (
    BoundingBox,
    Detection,
    DetectionBatch,
    ModelMetadata,
)
from ados.sdk.vision.frames import (
    DetectionCallback,
    Frame,
    FrameCallback,
)
from ados.sdk.vision.pose import Odometry, Pose
from ados.sdk.vision.subject import (
    VISION_SUBJECT_TOPIC,
    SubjectReleased,
    SubjectState,
    decode_subject_record,
)

if TYPE_CHECKING:
    from ados.plugins.ipc_client import PluginIpcClient


# ---------------------------------------------------------------------------
# VisionClient — ctx.vision facade.
# ---------------------------------------------------------------------------


class VisionClient:
    """``ctx.vision`` — the vision engine facade.

    Mirrors the host RPC surface for frame subscription, model registration,
    inference, and detection publishing, plus the visual-odometry pose helper.
    The ring resolver caches each camera's mapped ``/dev/shm`` region keyed by
    ``shm_name``.

    The client gates nothing itself; the host enforces ``vision.frame.read``,
    ``vision.model.register``, and ``vision.detection.publish``.
    """

    def __init__(
        self, ipc: PluginIpcClient, *, shm_dir: Path | None = None
    ) -> None:
        self._ipc = ipc
        self._resolver = _RingResolver(shm_dir=shm_dir)

    async def _request(
        self, method: str, capability: str, args: dict[str, Any]
    ) -> dict[str, Any]:
        """Send one vision RPC through whatever sender the IPC exposes.

        The IPC client owns the wire (request id, token, capability tag). This
        prefers a typed ``vision_*`` method when the client provides one and
        otherwise calls the generic request sender, shaping the args the host
        gates the method on. The host enforces the capability; this only tags
        it on the envelope.
        """
        send = getattr(self._ipc, "_send_request", None)
        if send is not None:
            env = await send(method, capability=capability, args=args)
            reply: dict[str, Any] = getattr(env, "args", {})
            return reply
        # Duck-typed fallback for stubs that expose a request shim directly.
        shim = self._ipc.vision_request  # type: ignore[attr-defined]
        reply = await shim(method, capability=capability, args=args)
        return reply

    async def subscribe_frames(
        self,
        callback: FrameCallback,
        *,
        camera_id: str | None = None,
    ) -> None:
        """Subscribe to frames, optionally filtered to one ``camera_id``.

        Sends the subscribe-frames RPC (gated on ``vision.frame.read``) then
        registers an event subscriber on the ``vision.frame`` topic. A
        ``camera_id`` of ``None`` receives every camera's frames; a filter is
        applied both in the RPC argument (so the host can narrow the stream)
        and in the resolver (so a broader host stream is still filtered
        locally). The host delivers matching descriptors as ``vision.deliver``
        events; this client resolves each to pixels and invokes ``callback``
        with the :class:`Frame`.
        """
        want = camera_id

        async def _on_event(payload: dict[str, Any]) -> None:
            descriptor = _decode_descriptor(payload)
            if descriptor is None:
                return
            if want is not None and descriptor.camera_id != want:
                return
            frame = self._resolver.resolve(descriptor)
            if frame is None:
                return
            result = callback(frame)
            if inspect.isawaitable(result):
                await result

        # Tell the engine to start (or widen) the stream toward this plugin.
        sub_args: dict[str, Any] = {}
        if camera_id is not None:
            sub_args["camera_id"] = camera_id
        await self._request(SUBSCRIBE_FRAMES, "vision.frame.read", sub_args)
        # Frame descriptors arrive as events on the reserved frame topic.
        await self._ipc.event_subscribe(VISION_FRAME_TOPIC, _on_event)

    async def subscribe_detections(
        self,
        callback: DetectionCallback,
        *,
        camera_id: str | None = None,
        embeddings: bool = False,
    ) -> None:
        """Subscribe to published detection batches, optionally filtered to one
        ``camera_id``. Gated on ``vision.detection.subscribe``.

        Sends the subscribe-detections RPC then registers a deliver handler. A
        ``camera_id`` of ``None`` receives every camera's batches; a filter is
        applied both in the RPC argument (so the host can narrow the stream) and
        locally (so a broader host stream is still filtered). The host delivers
        each batch as a ``vision.deliver_detection`` event whose ``batch`` field
        is the encoded :class:`DetectionBatch`; this decodes it and invokes
        ``callback`` with the batch.

        ``embeddings=True`` asks the engine for a per-detection appearance
        embedding: each box-bearing detection then carries
        ``attributes["embedding"]`` (an L2-normalized ``list[float]``) and
        ``attributes["embedding_model"]`` (the re-id model id, or
        ``"histogram"`` for the model-free colour descriptor). Compare two
        embeddings only when their ``embedding_model`` is equal. A detection
        without them (box-less, or a frame the engine could not embed) is
        motion-only.

        The deliver event carries no ``topic`` field, so it is routed explicitly
        by the IPC reader by method name (like ``mavlink.deliver``) rather than
        through the topic-based event surface.
        """
        want = camera_id

        async def _on_batch(payload: dict[str, Any]) -> None:
            raw = payload.get("batch")
            if not isinstance(raw, (bytes, bytearray, memoryview)):
                return
            try:
                batch = DetectionBatch.from_msgpack(bytes(raw))
            except (ValueError, KeyError, msgpack.UnpackException):
                return
            if want is not None and batch.camera_id != want:
                return
            result = callback(batch)
            if inspect.isawaitable(result):
                await result

        sub_args: dict[str, Any] = {}
        if camera_id is not None:
            sub_args["camera_id"] = camera_id
        if embeddings:
            sub_args["embeddings"] = True
        await self._request(
            SUBSCRIBE_DETECTIONS, "vision.detection.subscribe", sub_args
        )
        await self._ipc.vision_subscribe_detections(_on_batch)

    async def subscribe_subject(
        self,
        callback: Callable[[SubjectState | SubjectReleased], Awaitable[None] | None],
        *,
        camera_id: str | None = None,
    ) -> None:
        """Receive the designated subject's world state
        (:data:`VISION_SUBJECT_TOPIC`), optionally from one ``camera_id``.
        Gated on ``event.subscribe`` plus ``vision.subject.read``. Each event
        is decoded into a :class:`SubjectState`, or a :class:`SubjectReleased`
        when the subject is gone; one that does not decode is dropped."""
        want = camera_id

        async def _on_state(payload: dict[str, Any]) -> None:
            try:
                state = decode_subject_record(payload)
            except ValueError:
                return
            if want is not None and state.camera_id != want:
                return
            result = callback(state)
            if inspect.isawaitable(result):
                await result

        await self._ipc.event_subscribe(VISION_SUBJECT_TOPIC, _on_state)

    async def designate_track(
        self,
        camera_id: str,
        bbox: BoundingBox,
        *,
        class_label: str = "",
        confidence: float = 1.0,
        continues: bool = False,
    ) -> dict[str, Any]:
        """Designate the engine's single follow target on ``camera_id`` (the
        operator's click-to-follow pick), overriding the auto-lock. Gated on
        ``vision.track.designate``. Returns the engine's response args
        ``{designated: bool, track_id: int|None, camera_id: str,
        continued: bool}``.

        ``continues=True`` says the box is the operator's subject seen again
        after a loss, not a target of the plugin's own: the engine then keeps
        what it knows of that subject (``continued`` is true). It does so only
        while this plugin holds the motion lease and soon after the loss;
        otherwise the designation is an ordinary one."""
        args: dict[str, Any] = {
            "camera_id": camera_id,
            "bbox": bbox.to_dict(),
            "class_label": class_label,
            "confidence": float(confidence),
        }
        if continues:
            args["continue"] = True
        return await self._request(DESIGNATE_TRACK, "vision.track.designate", args)

    async def request_detection(self, camera_id: str, hold_s: float) -> dict[str, Any]:
        """Keep the engine's detector running on ``camera_id`` for ``hold_s``
        more seconds (``0`` releases this plugin's lease; at most
        ``MAX_DETECTION_HOLD_S``).

        The engine runs detection on a camera only while some consumer holds a
        lease on it, so a plugin that consumes detections renews well inside its
        hold while it needs them and releases when done. The host records this
        plugin as the lease owner. Gated on ``vision.track.designate``. Returns
        ``{camera_id: str, detecting: bool, until_ms: int|None}``; an unknown
        camera is an error.
        """
        if not 0 <= hold_s <= MAX_DETECTION_HOLD_S:
            raise ValueError(f"hold_s must be between 0 and {MAX_DETECTION_HOLD_S}")
        return await self._request(
            REQUEST_DETECTION,
            "vision.track.designate",
            {"camera_id": camera_id, "hold_ms": round(hold_s * 1000)},
        )

    async def register_model(self, model: ModelMetadata) -> dict[str, Any]:
        """Register an inference model with the engine. Carries the metadata as
        a msgpack blob the engine decodes. Gated on ``vision.model.register``.
        """
        return await self._request(
            REGISTER_MODEL,
            "vision.model.register",
            {"model": model.to_msgpack()},
        )

    async def infer(self, model_id: str, frame: Frame) -> list[Detection]:
        """Run a registered model against one frame on the shared backend and
        return its detections. Gated on ``vision.model.register``. The frame is
        passed by descriptor (the engine reads its own ring), so no pixels
        cross the RPC envelope. A frame whose slot the ring has since recycled
        is an error; infer on a fresher frame."""
        resp = await self._request(
            INFER,
            "vision.model.register",
            {
                "model_id": model_id,
                "descriptor": frame.descriptor.to_msgpack(),
            },
        )
        return _decode_infer_reply(resp).detections

    async def publish_detection(self, batch: DetectionBatch) -> dict[str, Any]:
        """Publish a detection batch on ``vision.detection``. Carries the batch
        as a msgpack blob. Gated on ``vision.detection.publish``."""
        return await self._request(
            PUBLISH_DETECTION,
            "vision.detection.publish",
            {"batch": batch.to_msgpack()},
        )

    async def publish_one(
        self, model_id: str, frame: Frame, detection: Detection
    ) -> dict[str, Any]:
        """Publish a single detection against one frame, building the
        :class:`DetectionBatch` from the frame's source camera and id. A
        convenience over :meth:`publish_detection` for the common
        one-box-per-frame case."""
        batch = DetectionBatch(
            model_id=model_id,
            camera_id=frame.descriptor.camera_id,
            frame_id=frame.descriptor.frame_id,
            ts_ms=frame.descriptor.ts_ns // 1_000_000,
            detections=[detection],
            # Carry the source frame's size so a consumer scales the pixel-space
            # box to the rendered frame instead of guessing.
            frame_width=frame.descriptor.width,
            frame_height=frame.descriptor.height,
        )
        return await self.publish_detection(batch)

    async def register_vio_component(self) -> dict[str, Any]:
        """Register this plugin as the visual-odometry MAVLink component so the
        FC attributes injected pose to a vision source. Call once before
        :meth:`inject_pose` / :meth:`inject_odometry`."""
        return await self._ipc.mavlink_register_component(
            VIO_COMPONENT_ID, "vio"
        )

    async def inject_pose(self, pose: Pose) -> dict[str, Any]:
        """Build a VISION_POSITION_ESTIMATE from ``pose`` and send it to the FC
        over the host's MAVLink path under the visual-odometry component id."""
        frame = pose.to_vision_position_estimate_frame()
        return await self._ipc.mavlink_send(
            frame, component_id=VIO_COMPONENT_ID
        )

    async def inject_odometry(self, odometry: Odometry) -> dict[str, Any]:
        """Build an ODOMETRY message from ``odometry`` (pose plus body-frame
        twist) and send it to the FC under the visual-odometry component id."""
        frame = odometry.to_odometry_frame()
        return await self._ipc.mavlink_send(
            frame, component_id=VIO_COMPONENT_ID
        )

    def close(self) -> None:
        """Release the cached ring mmaps. Idempotent."""
        self._resolver.close()
