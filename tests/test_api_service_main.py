"""The ados-api entrypoint's lifecycle edges.

Beyond serving routes, the process must get one thing right: when the HTTP
server dies on its own the process has to exit (so systemd restarts it).
"""

from __future__ import annotations

import asyncio
import sys
from types import SimpleNamespace

import pytest

import ados.services.api.__main__ as api_main

pytestmark = pytest.mark.posix


class _DeadServer:
    """A uvicorn server whose serve() returns at once (e.g. startup failed)."""

    def __init__(self, _config) -> None:
        self.should_exit = False

    async def serve(self, sockets=None) -> None:
        return None


class _IdleStateClient:
    connected = True

    async def connect(self, **_kwargs) -> None:
        return None

    async def read_loop(self) -> None:
        await asyncio.Event().wait()

    async def disconnect(self) -> None:
        return None


@pytest.mark.asyncio
async def test_the_process_exits_nonzero_when_the_http_server_dies(monkeypatch) -> None:
    """A process with no listener that stays up is never restarted by systemd."""
    config = SimpleNamespace(
        logging=SimpleNamespace(level="info"),
        agent=SimpleNamespace(profile="drone"),
    )
    monkeypatch.setattr(api_main, "load_config", lambda: config)
    monkeypatch.setattr(api_main, "publish_config_status", lambda *a: None)
    monkeypatch.setattr(api_main, "configure_logging", lambda *a, **k: None)
    monkeypatch.setattr(api_main, "StateIPCClient", _IdleStateClient)
    monkeypatch.setattr(api_main.uvicorn, "Server", _DeadServer)
    # The route tree is irrelevant here; stand in for the three modules main()
    # imports so the test exercises only the process lifecycle.
    monkeypatch.setitem(
        sys.modules,
        "ados.api.runtime",
        SimpleNamespace(StandaloneApiRuntime=lambda *a, **k: None),
    )
    monkeypatch.setitem(
        sys.modules, "ados.api.server", SimpleNamespace(create_app=lambda _r: None)
    )
    monkeypatch.setitem(
        sys.modules,
        "ados.api.internal_socket",
        SimpleNamespace(
            bind_internal_socket=lambda *_a: None,
            internal_socket_path=lambda: "/run/ados/api-internal.sock",
        ),
    )
    monkeypatch.setattr(api_main.uvicorn, "Config", lambda *a, **k: None)

    async def _no_seed(*_a) -> None:
        return None

    monkeypatch.setattr(api_main, "_seed_profile_conf_if_unset", _no_seed)

    code = await asyncio.wait_for(api_main.main(), timeout=2.0)

    assert code == 1


class _Log:
    def __init__(self) -> None:
        self.warnings: list[str] = []

    def info(self, *_a, **_k) -> None:
        return None

    def warning(self, _event, *, reason: str) -> None:
        self.warnings.append(reason)


@pytest.mark.asyncio
async def test_the_profile_seed_keeps_trying_until_a_probe_settles_it(monkeypatch) -> None:
    """A node whose probes tie at boot is seeded when hardware appears later."""
    import ados.bootstrap.profile_detect as detect
    import ados.core.profile as profile

    recorded: list[str] = []
    outcomes: list = [{"source": "default", "profile": "drone"}] * 9
    outcomes += [OSError("i2c busy"), {"source": "detected", "profile": "ground_station"}]

    def _redetect() -> dict:
        outcome = outcomes.pop(0)
        if isinstance(outcome, Exception):
            raise outcome
        return outcome

    monkeypatch.setattr(api_main, "_PROFILE_SEED_DELAY_S", 0)
    monkeypatch.setattr(api_main, "_PROFILE_SEED_RETRY_GAP_S", 0)
    monkeypatch.setattr(profile, "_read_profile_conf_value", lambda: None)
    monkeypatch.setattr(detect, "redetect", _redetect)
    monkeypatch.setattr(detect, "write_profile_conf", lambda p: recorded.append(p) or True)
    log = _Log()
    config = SimpleNamespace(agent=SimpleNamespace(profile="auto"))

    await asyncio.wait_for(api_main._seed_profile_conf_if_unset(config, log), timeout=5.0)

    assert recorded == ["ground_station"]
    # One line per reason, not one per attempt.
    assert log.warnings == ["the hardware probes are tied", "i2c busy"]


@pytest.mark.asyncio
async def test_the_profile_seed_stops_when_the_operator_picks_a_profile(monkeypatch) -> None:
    import ados.bootstrap.profile_detect as detect
    import ados.core.profile as profile

    chosen = iter([None, None, "visor"])
    monkeypatch.setattr(api_main, "_PROFILE_SEED_DELAY_S", 0)
    monkeypatch.setattr(api_main, "_PROFILE_SEED_RETRY_GAP_S", 0)
    monkeypatch.setattr(profile, "_read_profile_conf_value", lambda: next(chosen))
    monkeypatch.setattr(detect, "redetect", lambda: {"source": "default"})
    monkeypatch.setattr(
        detect, "write_profile_conf", lambda p: pytest.fail(f"overwrote the choice with {p}")
    )
    config = SimpleNamespace(agent=SimpleNamespace(profile="auto"))

    await asyncio.wait_for(api_main._seed_profile_conf_if_unset(config, _Log()), timeout=5.0)
