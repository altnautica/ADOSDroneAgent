"""Remote-access configuration."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field

from ados.core.paths import CLOUDFLARE_TUNNEL_TOKEN_PATH

from ._hints import REBOOT_MODEL


class CloudflareTunnelConfig(BaseModel):
    enabled: bool = False
    token_path: str = CLOUDFLARE_TUNNEL_TOKEN_PATH.as_posix()
    service_name: str = "cloudflared"
    setup_url: str = ""
    api_url: str = ""
    video_whep_url: str = ""
    mavlink_ws_url: str = ""


class RemoteAccessConfig(BaseModel):
    model_config = REBOOT_MODEL

    provider: Literal["none", "tailscale", "cloudflare"] = "none"
    public_urls: list[str] = Field(default_factory=list)
    cloudflare: CloudflareTunnelConfig = CloudflareTunnelConfig()
