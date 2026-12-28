# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 Altnautica — ADOS Drone Agent
"""The Unix-socket server the NPU inference sidecars share.

It speaks the :mod:`ados.services.vision.sidecar_protocol` codec and drives one
:class:`Backend`, the vendor runtime behind it.
"""

from __future__ import annotations

import asyncio
import contextlib
import faulthandler
import os
import sys
import threading
from pathlib import Path
from typing import Any, Protocol

from ados.services.vision.sidecar_protocol import (
    DenseRequest,
    EmbedRequest,
    HealthRequest,
    InferRequest,
    LoadModelRequest,
    ProtocolError,
    UnloadRequest,
    error_response,
    parse_request,
    read_message,
    write_message,
)

# The longest a model may run on one frame, and take to load, before the
# sidecar gives the device up for stuck. Shorter than the engine waits
# (`RUN_TIMEOUT` and `LOAD_TIMEOUT` of its sidecar backend).
RUN_DEADLINE_S = 2.0
LOAD_DEADLINE_S = 15.0


class Backend(Protocol):
    """The inference surface a sidecar server drives.

    A backend turns typed requests into response mappings already in the
    protocol shape (see :func:`ok_response` / :func:`error_response`). Both the
    RKNN and Hailo sidecars implement this so the socket plumbing is shared.
    The server serialises every call into a backend except :meth:`health`, so an
    implementation does not need its own locking.
    """

    def load_model(self, req: LoadModelRequest) -> dict[str, Any]: ...

    def infer(self, req: InferRequest) -> dict[str, Any]: ...

    def dense(self, req: DenseRequest) -> dict[str, Any]: ...

    def embed(self, req: EmbedRequest) -> dict[str, Any]: ...

    def unload(self, req: UnloadRequest) -> dict[str, Any]: ...

    def health(self) -> dict[str, Any]:
        """Whether the vendor runtime loads and finds its device. Runs beside an
        inference, so it touches no resident model."""
        ...

    def close(self) -> None:
        """Release every resident model and the device; the process is ending."""
        ...


class SidecarServer:
    """An asyncio Unix-socket server that frames requests, dispatches them to a
    :class:`Backend`, and frames the response back.

    Each connection is handled serially: a request is read, the backend runs
    (in a thread so a blocking NPU call does not stall the event loop), and the
    response is written before the next request is read. A backend exception
    becomes an ``error`` response so one bad request never drops the
    connection.

    Calls into the backend are serialised by one lock across every connection:
    the vendor runtimes are not thread-safe, and two clients must never run a
    load and an inference on the same runtime object at once.

    A backend call that outlives its deadline ends the process: the device or
    its runtime is stuck, nothing else frees it, and the service manager starts
    a fresh sidecar, which the engine loads its models into again.
    """

    def __init__(
        self,
        socket_path: str,
        backend: Backend,
        log: Any,
        *,
        run_deadline_s: float = RUN_DEADLINE_S,
        load_deadline_s: float = LOAD_DEADLINE_S,
    ) -> None:
        self._socket_path = socket_path
        self._backend = backend
        self._run_deadline_s = run_deadline_s
        self._load_deadline_s = load_deadline_s
        self._backend_lock = threading.Lock()
        self._log = log
        self._server: asyncio.AbstractServer | None = None

    async def serve_forever(self) -> None:
        path = Path(self._socket_path)
        path.parent.mkdir(parents=True, exist_ok=True)
        # Remove a stale socket so bind does not fail with EADDRINUSE.
        with contextlib.suppress(FileNotFoundError):
            path.unlink()

        self._server = await asyncio.start_unix_server(
            self._handle_client, path=str(path)
        )
        with contextlib.suppress(OSError):
            os.chmod(str(path), 0o660)
        self._log.info("sidecar_listening", socket=str(path))

        try:
            async with self._server:
                await self._server.serve_forever()
        except asyncio.CancelledError:
            self._log.info("sidecar_stopping", socket=str(path))
        finally:
            with contextlib.suppress(FileNotFoundError):
                path.unlink()
            # Waits out a call still on the device: its runtime must not be
            # released under it.
            self._call_locked(self._run_deadline_s, self._backend.close)

    async def _handle_client(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        try:
            while True:
                try:
                    raw = await read_message(reader)
                except ProtocolError as exc:
                    self._log.warning("sidecar_protocol_error", error=str(exc))
                    await self._safe_write(writer, error_response(str(exc)))
                    break
                if raw is None:
                    break
                response = await self._dispatch(raw)
                await write_message(writer, response)
        except (ConnectionResetError, BrokenPipeError):
            pass
        finally:
            with contextlib.suppress(Exception):
                writer.close()
                await writer.wait_closed()

    async def _dispatch(self, raw: dict[str, Any]) -> dict[str, Any]:
        try:
            req = parse_request(raw)
        except (ProtocolError, KeyError, ValueError) as exc:
            return error_response(f"bad request: {exc}")

        limit = self._run_deadline_s
        if isinstance(req, HealthRequest):
            try:
                return await asyncio.to_thread(self._backend.health)
            except Exception as exc:  # a vendor import can fail in any way
                return error_response(f"backend error: {exc}")
        if isinstance(req, LoadModelRequest):
            call: Any = self._backend.load_model
            limit = self._load_deadline_s
        elif isinstance(req, EmbedRequest):
            call = self._backend.embed
        elif isinstance(req, DenseRequest):
            call = self._backend.dense
        elif isinstance(req, UnloadRequest):
            call = self._backend.unload
        else:
            call = self._backend.infer

        # The backend call may block on the NPU, so run it off the loop.
        try:
            response: dict[str, Any] = await asyncio.to_thread(
                self._call_locked, limit, call, req
            )
            return response
        except Exception as exc:  # backend bug must not drop the connection
            self._log.error("sidecar_backend_error", error=str(exc))
            return error_response(f"backend error: {exc}")

    def _call_locked(self, limit: float, call: Any, *args: Any) -> Any:
        with self._backend_lock:
            # A stuck vendor call cannot be cancelled, and may hold the
            # interpreter lock: this timer runs in a C thread and ends the
            # process with every thread's stack on stderr.
            faulthandler.dump_traceback_later(limit, exit=True, file=sys.__stderr__ or sys.stderr)
            try:
                return call(*args)
            finally:
                faulthandler.cancel_dump_traceback_later()

    async def _safe_write(
        self, writer: asyncio.StreamWriter, payload: dict[str, Any]
    ) -> None:
        with contextlib.suppress(Exception):
            await write_message(writer, payload)
