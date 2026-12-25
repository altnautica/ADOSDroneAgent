"""Shared helpers for the ADOS CLI command groups."""

from __future__ import annotations

import os

# The GCS-facing LAN port is :8080, the agent's HTTP front. :8082 is where the
# front listens before the installer has bound it to the LAN port. Trying both
# means a CLI never falsely reports "agent not running" just because it is on
# the other port.
_LOCAL_CONTROL_PORTS = (8080, 8082)


def api_bases() -> list[str]:
    """Ordered local control-surface base URLs a CLI should try, primary first.

    An explicit ``ADOS_CONTROL_PORT`` overrides the search (the systemd unit pins
    the port per profile).
    """
    env = os.environ.get("ADOS_CONTROL_PORT", "").strip()
    if env.isdigit():
        return [f"http://localhost:{env}"]
    return [f"http://localhost:{port}" for port in _LOCAL_CONTROL_PORTS]


def default_api_base() -> str:
    """The primary local control-surface base URL (the first candidate)."""
    return api_bases()[0]
