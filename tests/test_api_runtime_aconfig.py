"""The standalone API runtime hands async callers the current config."""

from __future__ import annotations

from ados.api.runtime import StandaloneApiRuntime
from ados.core.config import ADOSConfig


class _Log:
    def info(self, *a, **k) -> None: ...

    def warning(self, *a, **k) -> None: ...


async def test_aconfig_returns_the_current_config(tmp_path):
    cfg = ADOSConfig()
    cfg.pairing.state_path = str(tmp_path / "pairing.json")
    runtime = StandaloneApiRuntime(
        cfg, state_client=None, log=_Log(), config_path=tmp_path / "config.yaml"
    )
    assert await runtime.aconfig() is runtime.config
