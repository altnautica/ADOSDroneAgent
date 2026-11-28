"""Device facades on :class:`ados.plugins.ipc.context.PluginContext`: video
sources."""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from ados.plugins.ipc_client import PluginIpcClient


class VideoClient:
    """``ctx.video`` facade.

    A driver plugin (e.g. a smart-camera / optical-pod driver) declares the
    camera and stream sources the agent's video pipeline should serve, so the
    operator never hand-types an RTSP URL. The host forwards the source list to
    the supervisor, which persists it and restarts the video pipeline.
    """

    def __init__(self, ipc: PluginIpcClient) -> None:
        self._ipc = ipc

    async def set_source(self, cameras: list[dict]) -> dict:
        """Configure the video pipeline's stream sources.

        ``cameras`` is a list of legs, each ``{"id", "source", "role"?,
        "codec"?}``: ``id`` names the stream path (the primary leg is
        ``main``), ``source`` is an RTSP/URL the pipeline pulls or
        ``publisher`` for a locally-encoded leg, and ``role`` (e.g. ``eo`` /
        ``ir`` / ``eo_wide``) and ``codec`` are advisory. Applying a new list
        restarts the video pipeline. Requires the ``video.source.set``
        capability.

        Returns ``{"ok": bool, "count": int, "restarted": bool}`` (or a
        ``not_available`` shape when the supervisor is unreachable).
        """
        return await self._ipc.video_source_set(cameras)
