"""Cloudflare tunnel-token helpers.

Extracts an operator-supplied tunnel token and persists it to a
root-owned secret file plus the on-disk remote-access config.
"""

from __future__ import annotations

import os
import shutil
from pathlib import Path
from typing import Any

from ados.core import remote_access_sync
from ados.setup._persist import persist_config
from ados.setup.models import SetupActionResult

from ._constants import _TOKEN_RE


def extract_cloudflare_token(value: str) -> str:
    """Extract a tunnel token from a raw token or Cloudflare install command."""
    candidate = value.strip()
    match = _TOKEN_RE.search(candidate)
    if match:
        candidate = match.group(1)
    candidate = candidate.strip().strip("'\"")
    if not candidate or any(ch.isspace() for ch in candidate):
        raise ValueError("Cloudflare tunnel token could not be found")
    if len(candidate) < 20:
        raise ValueError("Cloudflare tunnel token is too short")
    return candidate


def install_cloudflare_token(runtime: Any, token_or_script: str) -> SetupActionResult:
    """Persist a Cloudflare tunnel token, enable remote access, apply it.

    When the tunnel was already enabled the config write changes no posture,
    so the unit is restarted here to pick up the new token; otherwise the
    config write's own posture sync starts it.
    """
    token = extract_cloudflare_token(token_or_script)
    cf = runtime.config.remote_access.cloudflare
    was_enabled = runtime.config.remote_access.provider == "cloudflare" and bool(cf.enabled)
    token_path = Path(cf.token_path)
    try:
        token_path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(str(token_path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(token)
            fh.write("\n")
    except OSError as exc:
        return SetupActionResult(ok=False, message=f"Could not write token: {exc}")

    failed = persist_config(
        runtime,
        {
            "remote_access.provider": "cloudflare",
            "remote_access.cloudflare.enabled": True,
        },
        what="Cloudflare remote access",
    )
    if failed is not None:
        return failed

    data: dict[str, object] = {
        "token_path": str(token_path),
        "cloudflared_installed": bool(shutil.which("cloudflared")),
    }
    if was_enabled:
        restart = remote_access_sync.restart_tunnel_unit(str(cf.service_name))
        data["tunnel_restart"] = restart
        if restart.get("ok"):
            message = "Cloudflare tunnel token installed and the tunnel restarted with it."
        else:
            message = (
                "Cloudflare tunnel token installed, but restarting the tunnel failed: "
                f"{restart.get('error')}"
            )
    else:
        message = "Cloudflare tunnel token installed and the tunnel enabled."
    return SetupActionResult(ok=True, message=message, data=data)


__all__ = [
    "extract_cloudflare_token",
    "install_cloudflare_token",
]
