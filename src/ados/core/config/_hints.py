"""Schema hints for the settings surfaces.

A config field whose owning service reads it only at startup carries
``"x-reboot": true`` in the emitted schema, so every settings surface
(dashboard, cockpit, TUI) flags a change to it as taking effect after a
restart instead of showing it as live. A model marked with
:data:`REBOOT_MODEL` marks every field under it; a single field takes
``Field(..., json_schema_extra=REBOOT)``.
"""

from __future__ import annotations

from pydantic import ConfigDict

REBOOT: dict[str, bool] = {"x-reboot": True}

REBOOT_MODEL = ConfigDict(json_schema_extra=REBOOT)

__all__ = ["REBOOT", "REBOOT_MODEL"]
