"""Request + response models for the setup routes."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, Field

from ados.setup.models import (
    AdvancedApplyRequest,
    DisplayInstallRequest,
    NetworkApplyRequest,
    RegulatoryApplyRequest,
    UiApplyRequest,
    WfbApplyRequest,
)


class CloudflareTokenRequest(BaseModel):
    token_or_script: str


class ProfileChoiceRequest(BaseModel):
    profile: Literal["drone", "ground_station", "visor"]
    ground_role: Literal["direct", "relay", "receiver"] | None = Field(default=None)
    auto_restart: bool = Field(
        default=False,
        description=(
            "When true and the profile actually changed, dispatch a "
            "non-blocking agent restart so the new profile's "
            "services come up without operator follow-up."
        ),
    )


class ApplyRequest(BaseModel):
    """Combined batch-apply payload sent by the settings sheet.

    Each field is optional. The route iterates the present sections in
    a fixed dependency order, calls each section's setter, and undoes
    the applied sections on the first failure. ``force`` is the armed
    override the control surface's interlock reads.
    """

    profile: ProfileChoiceRequest | None = None
    network: NetworkApplyRequest | None = None
    ui: UiApplyRequest | None = None
    wfb: WfbApplyRequest | None = None
    regulatory: RegulatoryApplyRequest | None = None
    display: DisplayInstallRequest | None = None
    advanced: AdvancedApplyRequest | None = None
    force: bool = False


class ApplyResultSection(BaseModel):
    ok: bool
    message: str
    data: dict[str, object] = Field(default_factory=dict)


class ApplyResponse(BaseModel):
    """Per-section apply outcome.

    ``overall`` is True only when every present section returned ok.
    ``rolled_back`` lists the sections whose changes were undone because
    a section failed. ``rollback_failed`` names each section that is
    still changed, with the reason.
    """

    overall: bool
    sections: dict[str, ApplyResultSection] = Field(default_factory=dict)
    rolled_back: list[str] = Field(default_factory=list)
    rollback_failed: dict[str, str] = Field(default_factory=dict)


class CloudflareVerifyResponse(BaseModel):
    reachable: bool
    status_code: int | None = None
    latency_ms: int | None = None
    target_url: str | None = None
    error: str | None = None


