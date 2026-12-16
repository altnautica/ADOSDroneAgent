"""Tests for ``ados.core.pairing.PairingManager``.

Focus on the persisted state file: it must be written via the shared
atomic helper (sensitive data, 0o600 mode), and the manager must round
trip claim / unpair through that file.
"""

from __future__ import annotations

import json
import os
import stat
from pathlib import Path

import pytest

from ados.core.pairing import PairingManager


@pytest.fixture
def state_file(tmp_path: Path) -> Path:
    return tmp_path / "pairing.json"


@pytest.mark.posix
def test_claim_persists_with_0o600_mode(state_file: Path) -> None:
    mgr = PairingManager(state_path=str(state_file))
    mgr.claim("user-1")
    assert stat.S_IMODE(os.stat(state_file).st_mode) == 0o600
    on_disk = json.loads(state_file.read_text())
    assert on_disk["paired"] is True
    assert on_disk["owner_id"] == "user-1"
    assert on_disk["api_key"].startswith("ados_")


def test_claim_drops_the_code_fields_an_older_agent_left(state_file: Path) -> None:
    """A file written while pair codes existed carries a code and a pending
    key. The claim mints its own key and writes only the four paired keys."""
    state_file.write_text(
        json.dumps({"pairing_code": "ABC234", "code_created_at": 1.0, "pending_api_key": "ados_old"})
    )
    mgr = PairingManager(state_path=str(state_file))
    key = mgr.claim("user-1")
    assert key != "ados_old"
    on_disk = json.loads(state_file.read_text())
    assert set(on_disk) == {"paired", "api_key", "owner_id", "paired_at"}
    assert on_disk["api_key"] == key


@pytest.mark.posix
def test_unpair_persists_with_0o600_mode(state_file: Path) -> None:
    mgr = PairingManager(state_path=str(state_file))
    mgr.claim("user-1")
    mgr.unpair()
    assert stat.S_IMODE(os.stat(state_file).st_mode) == 0o600
    on_disk = json.loads(state_file.read_text())
    assert on_disk == {}


def test_state_round_trips_after_reinit(state_file: Path) -> None:
    mgr = PairingManager(state_path=str(state_file))
    key = mgr.claim("user-2")
    # Re-instantiate from the on-disk state.
    mgr2 = PairingManager(state_path=str(state_file))
    assert mgr2.is_paired
    assert mgr2.api_key == key
    assert mgr2.owner_id == "user-2"


def test_no_temp_files_left_after_save(state_file: Path) -> None:
    mgr = PairingManager(state_path=str(state_file))
    mgr.claim("user-3")
    leftovers = [p for p in state_file.parent.iterdir() if p.suffix == ".tmp"]
    assert leftovers == []


def _write_behind_the_cache(state_file: Path, state: dict, mtime: float) -> None:
    """Another process writes ``state`` within the same mtime tick the reader
    last loaded at, so the reader's mtime check cannot notice it."""
    state_file.write_text(json.dumps(state))
    os.utime(state_file, (mtime, mtime))


def test_a_second_claim_against_a_stale_cache_is_refused(state_file: Path) -> None:
    _write_behind_the_cache(state_file, {}, 1_000.0)
    stale = PairingManager(state_path=str(state_file))
    _write_behind_the_cache(
        state_file,
        {"paired": True, "api_key": "ados_first", "owner_id": "a", "paired_at": 1.0},
        1_000.0,
    )
    with pytest.raises(ValueError):
        stale.claim("b")
    assert json.loads(state_file.read_text())["api_key"] == "ados_first"


def test_a_writer_never_replaces_an_unreadable_file(state_file: Path) -> None:
    from ados.core.pairing import PairingStateUnreadable

    mgr = PairingManager(state_path=str(state_file))
    state_file.write_text("{not json")
    with pytest.raises(PairingStateUnreadable):
        mgr.claim("u")
    assert state_file.read_text() == "{not json"
