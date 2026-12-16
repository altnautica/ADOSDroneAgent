"""Pairing manager for ADOS Drone Agent."""

from __future__ import annotations

import contextlib
import hmac
import json
import os
import secrets
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any

from ados.core import _flock
from ados.core.atomic import atomic_write_json
from ados.core.logging import get_logger
from ados.core.paths import PAIRING_JSON

log = get_logger("pairing")

PAIRING_STATE_PATH = str(PAIRING_JSON)
# How long a writer waits for another writer's lock before giving up. A holder
# keeps it for one read plus one atomic write.
WRITE_LOCK_TIMEOUT_S = 10.0
_LOCK_POLL_S = 0.02


def lock_path_for(state_path: Path) -> Path:
    """The lock file serialising writers of ``state_path``: the sibling
    ``<name>.lock``. The native control front takes the same lock, so a write
    here can never overwrite a claim made there."""
    return state_path.with_name(state_path.name + ".lock")


class PairingStateUnreadable(RuntimeError):
    """The pairing file exists but cannot be read; a writer refuses to replace
    it, since it may hold a live pairing."""


class PairingManager:
    """Manages pairing state and API key validation.

    The residual Python API holds one instance, but the Rust control front
    owns the pairing routes and writes ``pairing.json`` itself (claim,
    unpair). An in-memory snapshot would diverge from disk
    as soon as the front changed the file, so the mtime-tracked reload
    below re-reads it whenever it changes.
    """

    def __init__(self, state_path: str = PAIRING_STATE_PATH):
        self._state_path = Path(state_path)
        self._state: dict[str, Any] = {}
        self._last_loaded_mtime: float = 0.0
        self._load_state()

    def _load_state(self) -> None:
        if self._state_path.exists():
            try:
                self._state = json.loads(self._state_path.read_text())
                log.info("pairing_state_loaded", paired=self._state.get("paired", False))
            except (json.JSONDecodeError, OSError) as e:
                log.warning("pairing_state_load_failed", error=str(e))
                self._state = {}
        else:
            self._state = {}
        try:
            self._last_loaded_mtime = self._state_path.stat().st_mtime
        except OSError:
            self._last_loaded_mtime = 0.0

    def _maybe_reload(self) -> None:
        """Reload state when the on-disk pairing.json is newer than the
        copy we have in memory.

        Cheap: one stat() call per public read. The file is ~200 bytes,
        the reload itself only fires on mtime change. Without this the
        reading process serves stale state forever once another process
        claims or unpairs the node.
        """
        try:
            mtime = self._state_path.stat().st_mtime
        except OSError:
            return
        if mtime > self._last_loaded_mtime:
            self._load_state()

    def _save_state(self) -> None:
        atomic_write_json(self._state_path, self._state, indent=2)
        try:
            self._last_loaded_mtime = self._state_path.stat().st_mtime
        except OSError:
            pass
        log.debug("pairing_state_saved")

    @contextlib.contextmanager
    def _write_lock(self) -> Iterator[None]:
        """Hold the cross-process pairing write lock (``flock`` on the sibling
        ``.lock`` file, bounded wait)."""
        lock_path = lock_path_for(self._state_path)
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            deadline = time.monotonic() + WRITE_LOCK_TIMEOUT_S
            while True:
                try:
                    _flock.try_lock(fd, shared=False)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        raise TimeoutError(f"pairing lock {lock_path} held too long") from None
                    time.sleep(_LOCK_POLL_S)
            try:
                yield
            finally:
                _flock.unlock(fd)
        finally:
            os.close(fd)

    def _mutate(self, change: Callable[[dict[str, Any]], bool]) -> None:
        """Read-modify-write ``pairing.json`` under the write lock.

        The state is re-read from disk inside the lock, never taken from this
        process's cached copy: another process (the native front's claim, a
        sibling Python process) may have written since. ``change`` edits the
        fresh state in place and returns whether anything needs saving. A file
        that exists but cannot be parsed is never overwritten.
        """
        with self._write_lock():
            if self._state_path.exists():
                try:
                    fresh = json.loads(self._state_path.read_text())
                except (json.JSONDecodeError, OSError) as e:
                    raise PairingStateUnreadable(str(e)) from e
                if not isinstance(fresh, dict):
                    raise PairingStateUnreadable("pairing state is not an object")
            else:
                fresh = {}
            self._state = fresh
            if change(self._state):
                self._save_state()

    @staticmethod
    def generate_api_key() -> str:
        """Generate a secure API key with ados_ prefix."""
        return "ados_" + secrets.token_urlsafe(32)

    @property
    def is_paired(self) -> bool:
        self._maybe_reload()
        paired: bool = self._state.get("paired", False)
        return paired

    @property
    def api_key(self) -> str | None:
        self._maybe_reload()
        return self._state.get("api_key") if self._state.get("paired", False) else None

    @property
    def owner_id(self) -> str | None:
        self._maybe_reload()
        return self._state.get("owner_id") if self._state.get("paired", False) else None

    def claim(self, user_id: str) -> str:
        """Claim this agent for a user. Returns the freshly minted API key.

        The already-paired check runs under the write lock against the state
        on disk, so two concurrent claims cannot both succeed. The written
        state carries only the four paired keys.
        """
        result: dict[str, str] = {}

        def change(state: dict[str, Any]) -> bool:
            if state.get("paired"):
                raise ValueError("Already paired. Unpair first.")
            key = self.generate_api_key()
            state.clear()
            state["paired"] = True
            state["api_key"] = key
            state["owner_id"] = user_id
            state["paired_at"] = time.time()
            result["key"] = key
            return True

        self._mutate(change)
        log.info("pairing_claimed", user_id=user_id)
        return result["key"]

    def unpair(self) -> None:
        """Clear pairing state: the paired flag, key and owner all drop."""
        previous: dict[str, object] = {}
        with self._write_lock():
            # Unpair is how an unreadable file is recovered, so it does not
            # read the old state strictly: it replaces it.
            try:
                previous["owner"] = json.loads(self._state_path.read_text()).get("owner_id")
            except (json.JSONDecodeError, OSError, AttributeError):
                previous["owner"] = None
            self._state = {}
            self._save_state()
        log.info("pairing_unpaired", previous_owner=previous.get("owner"))

    def validate_key(self, key: str) -> bool:
        """Check if a given API key matches the stored one."""
        self._maybe_reload()
        if not self._state.get("paired", False):
            return True  # When unpaired, all access is open
        stored = self._state.get("api_key")
        if not isinstance(stored, str) or not stored or not isinstance(key, str):
            return False
        return hmac.compare_digest(key.encode(), stored.encode())
