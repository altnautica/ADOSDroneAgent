"""The residual FastAPI app behind the native control front.

The native front (``ados-control``) owns the LAN port, authenticates every
request, and serves every route except a fixed set of permanent prefixes, which
it forwards here over the internal Unix socket (see
``ados.api.internal_socket``). This app mounts only those prefixes:

* ``/api/v1/setup`` — the setup facade
* ``/api/v1/display`` — the LCD/OLED display surface
* ``/api/peripherals`` — the hardware scan
* ``/api/v1/peripherals`` — the peripheral plugin registry

The front never forwards anything else, so a router mounted outside these
prefixes would be unreachable. ``tests/api/test_residual_surface.py`` pins it.
"""

from __future__ import annotations

from typing import Any

from fastapi import FastAPI
from fastapi.middleware.cors import CORSMiddleware

from ados import __version__
from ados.api.deps import set_agent_app
from ados.api.routes import (
    display,
    peripherals,
    peripherals_v1,
    setup,
)
from ados.api.runtime import ensure_api_runtime
from ados.core.config.security import is_own_tailnet_origin


class _AgentCORSMiddleware(CORSMiddleware):
    """The configured allow-list plus this node's own tailnet pages."""

    def is_allowed_origin(self, origin: str) -> bool:
        return super().is_allowed_origin(origin) or is_own_tailnet_origin(origin)


def create_app(agent: Any) -> FastAPI:
    """Create and configure the FastAPI application."""
    api_runtime = ensure_api_runtime(agent)
    set_agent_app(api_runtime)

    app = FastAPI(
        title="ADOS Drone Agent",
        version=__version__,
        # No interactive docs, no schema: nothing legitimate browses this app,
        # and the front would never forward those paths anyway.
        docs_url=None,
        redoc_url=None,
        openapi_url=None,
    )

    # CORS
    cors_config = api_runtime.config.security.api
    if cors_config.cors_enabled:
        app.add_middleware(
            _AgentCORSMiddleware,
            allow_origins=cors_config.effective_cors_origins,
            allow_credentials=True,
            allow_methods=["*"],
            allow_headers=["*"],
        )

    # No auth layer and no rate limiter here: the app listens only on the
    # internal Unix socket, and the front authenticates and charges each
    # caller's budget before it forwards a request.

    app.include_router(setup.router, prefix="/api")
    app.include_router(display.router, prefix="/api")
    app.include_router(peripherals.router, prefix="/api")
    app.include_router(peripherals_v1.router, prefix="/api")

    return app
