"""How a ground station shares its hotspots' airtime between its drones."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field, model_validator


class FleetPolicyConfig(BaseModel):
    """The rules the ground station's video quality controller follows.

    Every drone streams at ``grid_tier``. A drone someone is focused on is
    also watched at full quality, up to ``max_focus`` drones at once. A hotspot
    whose channel stays busier than ``busy_high_pct`` lowers the drones on it
    that nobody is focused on, one tier at a time, and raises them again once
    it stays quieter than ``busy_low_pct``. Read on every pass, so a change
    applies at once.
    """

    grid_tier: Literal["thumb", "low", "grid"] = Field(
        default="grid",
        title="Video wall quality",
        description="What every drone streams while nobody is focused on it.",
    )
    max_focus: int = Field(
        default=4,
        ge=1,
        le=24,
        title="Drones in focus at once",
        description="One more takes the place of the drone focused longest.",
    )
    busy_high_pct: int = Field(
        default=70,
        ge=2,
        le=100,
        title="Lower quality above this airtime",
        description="Percent of time the hotspot's channel is busy.",
    )
    busy_low_pct: int = Field(
        default=50,
        ge=1,
        le=99,
        title="Raise quality below this airtime",
        description="Percent of time the hotspot's channel is busy.",
    )

    @model_validator(mode="after")
    def _low_below_high(self) -> FleetPolicyConfig:
        if self.busy_low_pct >= self.busy_high_pct:
            raise ValueError(
                "fleet.policy.busy_low_pct must be less than "
                "fleet.policy.busy_high_pct"
            )
        return self


class FleetConfig(BaseModel):
    policy: FleetPolicyConfig = FleetPolicyConfig()
