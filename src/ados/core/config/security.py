"""API security configuration."""

from __future__ import annotations

import json
import os
import re
from pathlib import Path

from pydantic import BaseModel, Field

from ados.core._paths_generated import run_path

DEFAULT_CORS_ORIGINS: list[str] = [
    "http://localhost:4000",
    "http://127.0.0.1:4000",
    "http://localhost:4001",
    "http://127.0.0.1:4001",
    # The hosted Mission Control (where most operators run it). A ground station
    # on a personal computer answers that page at 127.0.0.1, so its origin has to
    # be allowed or the browser drops every reply. Two lists, one contract.
    "https://command.altnautica.com",
]


def is_own_tailnet_origin(origin: str, status_path: Path | None = None) -> bool:
    """Whether ``origin`` is an HTTPS page on a name in this node's own tailnet.

    An operator may serve Mission Control from their own tailnet. Anyone can
    publish a page on a tailnet name of their own, so the suffix must be the one
    in the ``tailscale-status`` sidecar, read per call so a login applies without
    a restart. The Rust half allows the same origins (``OwnTailnet::owns_origin``).
    """
    if not origin.startswith("https://"):
        return False
    try:
        status = json.loads((status_path or run_path("tailscale-status")).read_bytes())
    except (OSError, ValueError):
        return False
    suffix = status.get("tailnet") if isinstance(status, dict) else None
    suffix = suffix.strip(".").lower() if isinstance(suffix, str) else ""
    if not suffix:
        return False
    pattern = rf"https://([a-z0-9-]+\.)+{re.escape(suffix)}(:[0-9]+)?"
    return re.fullmatch(pattern, origin) is not None


class ApiSecurityConfig(BaseModel):
    api_key: str = ""
    cors_enabled: bool = True
    # Default origins ALWAYS apply unless an explicit override env var
    # is set. Ops files (/etc/ados/security.yaml) only need to populate
    # `cors_origins_extra` to allow additional origins; the defaults
    # are preserved automatically. This avoids the common
    # foot-gun where a deployment override drops localhost:4000 and
    # the local-dev Mission Control can no longer reach the agent.
    cors_origins: list[str] = Field(default_factory=lambda: list(DEFAULT_CORS_ORIGINS))
    # Additional origins added on top of the defaults. Empty by
    # default. The effective allowlist is `defaults | extras`.
    cors_origins_extra: list[str] = Field(default_factory=list)

    @property
    def effective_cors_origins(self) -> list[str]:
        """Return the deduped union of defaults + configured + extras.

        Defaults are ALWAYS merged in so a deployment yaml that sets
        `cors_origins:` to a custom list does not accidentally drop
        the local-dev Mission Control origins. To truly replace the
        allowlist (rare), set the `ADOS_CORS_ORIGINS_OVERRIDE` env
        var to a comma-separated list — that fully replaces.
        """
        override = os.environ.get("ADOS_CORS_ORIGINS_OVERRIDE", "").strip()
        if override:
            return [o.strip() for o in override.split(",") if o.strip()]
        seen: set[str] = set()
        merged: list[str] = []
        for origin in (
            *DEFAULT_CORS_ORIGINS,
            *self.cors_origins,
            *self.cors_origins_extra,
        ):
            if origin and origin not in seen:
                seen.add(origin)
                merged.append(origin)
        return merged


class SecurityConfig(BaseModel):
    api: ApiSecurityConfig = ApiSecurityConfig()
    hmac_enabled: bool = False
    hmac_secret: str = ""
    # Setup-webapp auth posture. False (default) trusts any browser served
    # the static webapp from this agent's own listening port (same-origin).
    # True requires an X-ADOS-Setup-Token header on every setup mutation;
    # the token is generated at first boot and printed by the CLI.
    setup_token_required: bool = False


class McpConfig(BaseModel):
    """The AI control surface's posture, read by the LAN auth edge.

    Off by default, so the MCP token path stays inert until an operator opts
    in.
    """

    token_accept_enabled: bool = False
