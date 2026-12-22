"""API surface configuration: the Mission Control URL the agent advertises."""

from __future__ import annotations

from pydantic import BaseModel


class ApiConfig(BaseModel):
    # Optional explicit Mission Control URL surfaced through the setup
    # facade. When empty, the agent only advertises localhost:4000 to
    # operators who reached the setup webapp from localhost; everyone
    # else sees no link. Set this if Mission Control is reachable at a
    # known address (LAN IP, mDNS, tunnel, etc.).
    mission_control_url: str = ""
