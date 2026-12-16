"""Pairing key checks are constant time."""

from __future__ import annotations

import hmac

from ados.core import pairing


def test_validate_key_uses_a_constant_time_compare(monkeypatch) -> None:
    seen: list[bytes] = []
    real = hmac.compare_digest

    def spy(a, b):
        seen.append(a)
        return real(a, b)

    monkeypatch.setattr(pairing.hmac, "compare_digest", spy)
    pm = pairing.PairingManager.__new__(pairing.PairingManager)
    pm._state = {"paired": True, "api_key": "ados_key"}
    pm._maybe_reload = lambda: None
    assert pm.validate_key("ados_key")
    assert not pm.validate_key("other")
    assert seen == [b"ados_key", b"other"]
