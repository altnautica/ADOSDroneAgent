"""The ``fleet.policy`` section: defaults, bounds, and a bad pair of limits."""

from __future__ import annotations

import pytest
from pydantic import ValidationError

from ados.core.config import FleetConfig, FleetPolicyConfig, load_config


def test_the_shipped_policy() -> None:
    assert FleetConfig().policy.model_dump() == {
        "grid_tier": "grid",
        "max_focus": 4,
        "busy_high_pct": 70,
        "busy_low_pct": 50,
    }


@pytest.mark.parametrize(
    "bad",
    [
        # Full quality for every drone is what focus is for.
        {"grid_tier": "main"},
        {"max_focus": 0},
        {"max_focus": 25},
        {"busy_high_pct": 101},
        # Equal limits would lower and raise on the same reading.
        {"busy_low_pct": 70},
        {"busy_high_pct": 50},
    ],
)
def test_an_unusable_policy_is_refused(bad: dict[str, object]) -> None:
    with pytest.raises(ValidationError):
        FleetPolicyConfig(**bad)


def test_one_bad_value_falls_back_and_keeps_the_rest(tmp_path) -> None:
    path = tmp_path / "config.yaml"
    path.write_text("fleet:\n  policy:\n    max_focus: 99\n    grid_tier: low\n")
    policy = load_config(path).fleet.policy
    assert (policy.max_focus, policy.grid_tier) == (4, "low")
