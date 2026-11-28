"""The client-route check skips generated contract mirrors.

`agent-api.generated.ts` (and its Kotlin twin) carries the agent's whole route
table, WebSocket and stream routes included, as data. It calls nothing, so
reading it as client usage reports every WebSocket entry as an unserved GET.
The mirrors are pinned to the codegen by sha256 instead.
"""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

_SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "check-api-surface.py"
_spec = importlib.util.spec_from_file_location("check_api_surface", _SCRIPT)
assert _spec is not None and _spec.loader is not None
chk = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(chk)
scan = sys.modules["api_surface.scan"]
sites = sys.modules["api_surface.sites"]

TABLE = [("GET", "/api/status".split("/"))]


@pytest.mark.parametrize(
    ("name", "generated"),
    [
        ("agent-api.generated.ts", True),
        ("AgentApi.generated.kt", True),
        ("agent-api.ts", False),
        ("generated.ts", False),
    ],
)
def test_generated_mirrors_are_recognised_by_name(name: str, generated: bool) -> None:
    assert sites.is_generated_source(Path(name)) is generated


def _run(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> int:
    monkeypatch.setattr(scan, "CLIENTS", [("fixture", tmp_path, {".ts", ".kt"})])
    monkeypatch.setattr(scan, "served_paths", lambda: TABLE)
    return scan.main([])


def test_a_generated_route_table_is_not_scanned(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "client.ts").write_text('await get("/api/status");\n')
    (tmp_path / "agent-api.generated.ts").write_text(
        'export const AGENT_ROUTES = [{ method: "GET", path: "/api/v1/ws/never" }];\n'
    )
    (tmp_path / "AgentApi.generated.kt").write_text('val ROUTE = "api/v1/never"\n')
    assert _run(tmp_path, monkeypatch) == 0


def test_the_same_literal_in_hand_written_code_still_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "agent-api.ts").write_text('await get("/api/v1/ws/never");\n')
    assert _run(tmp_path, monkeypatch) == 1
