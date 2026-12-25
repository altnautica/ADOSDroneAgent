"""`ados hardware` reads and clears the snapshot the agent persists."""

from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest
from click.testing import CliRunner

from ados.cli import hardware

#: The document the agent writes: a UTC `Z` timestamp and its item rows.
SNAPSHOT = {
    "profile": "ground_station",
    "ground_role": "direct",
    "items": [
        {"id": "board", "label": "Compute", "required": True, "state": "ok", "detail": "Pi 4B"},
        {"id": "lcd", "label": "Display", "required": False, "state": "missing", "detail": "none"},
    ],
}


@pytest.fixture
def snapshot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    path = tmp_path / "hardware-state.json"
    monkeypatch.setattr(hardware, "HARDWARE_STATE_PATH", path)
    return path


def test_show_prints_the_items_by_need(snapshot: Path) -> None:
    ran = datetime.now(timezone.utc) - timedelta(seconds=40)
    doc = {**SNAPSHOT, "last_run": ran.strftime("%Y-%m-%dT%H:%M:%SZ")}
    snapshot.write_text(json.dumps(doc), encoding="utf-8")

    out = CliRunner().invoke(hardware.hardware_group, ["show"])

    assert out.exit_code == 0, out.output
    lines = out.output.splitlines()
    assert lines[0].startswith("Profile: ground_station / direct  (last_run 4")
    assert [line.split()[0] for line in lines[1:]] == ["Required:", "[OK", "Optional:", "[MISS]"]

    out = CliRunner().invoke(hardware.hardware_group, ["show", "--json"])
    assert json.loads(out.output) == doc


@pytest.mark.parametrize("text", [None, "{not json", "[]"])
def test_no_readable_snapshot_exits_non_zero(snapshot: Path, text: str | None) -> None:
    if text is not None:
        snapshot.write_text(text, encoding="utf-8")
    out = CliRunner().invoke(hardware.hardware_group, ["show", "--json"])
    assert out.exit_code == 1
    assert json.loads(out.output) == {"ok": False, "kind": "no_snapshot"}


def test_bust_cache_deletes_the_snapshot_and_tolerates_its_absence(snapshot: Path) -> None:
    snapshot.write_text("{}", encoding="utf-8")
    for _ in range(2):
        out = CliRunner().invoke(hardware.hardware_group, ["bust-cache", "--quiet"])
        assert out.exit_code == 0, out.output
        assert not snapshot.exists()
