"""Plugin settings (the ``plugins:`` block).

The native plugin host reads this block: ``registry_url`` is the public plugin
registry its daily update check and revocation-list fetch query.
"""

from __future__ import annotations

from pydantic import BaseModel

DEFAULT_REGISTRY_URL = "https://registry.altnautica.com"


class PluginsConfig(BaseModel):
    registry_url: str = DEFAULT_REGISTRY_URL
