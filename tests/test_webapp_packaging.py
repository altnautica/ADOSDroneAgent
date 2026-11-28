"""Operator UI bundle contract.

The dashboard and cockpit SPAs ship as committed build output under
``src/ados/dashboard/static/`` and ``src/ados/cockpit/static/``
(``scripts/build-dashboard.sh``, ``scripts/build-cockpit.sh``). The
installer's ``ui_bundles`` step stages them from the source tree into
``/opt/ados/share/{dashboard,cockpit}``, where the native HTTP front serves
them. They are not Python package data: the agent wheel carries neither.
The staging path is named ``static/`` rather than ``dist/`` because the
top-level ``.gitignore`` excludes ``dist/`` directories.
"""

from __future__ import annotations

import tomllib
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent
BUNDLES = ("dashboard", "cockpit")


@pytest.mark.parametrize("name", BUNDLES)
def test_committed_bundle_has_an_entry(name: str) -> None:
    """The installer stages ``static/`` only when it holds an index.html."""
    index = REPO / "src" / "ados" / name / "static" / "index.html"
    assert index.is_file(), f"missing committed {name} bundle entry at {index}"
    assert index.stat().st_size > 0, f"{name} index.html is empty"


@pytest.mark.parametrize("name", BUNDLES)
def test_bundle_is_not_a_python_package(name: str) -> None:
    """Neither bundle rides in the wheel: no package marker, no package-data."""
    assert not (REPO / "src" / "ados" / name / "__init__.py").exists()
    setuptools = tomllib.loads((REPO / "pyproject.toml").read_text())["tool"]["setuptools"]
    assert f"ados.{name}" not in setuptools.get("package-data", {})
    assert f"ados.{name}*" in setuptools["packages"]["find"]["exclude"]
