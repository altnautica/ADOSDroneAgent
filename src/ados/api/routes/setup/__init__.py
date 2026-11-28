"""Universal setup and onboarding API routes.

This package exposes a single :data:`router` mounted at ``/v1/setup``
that aggregates every onboarding-wizard endpoint from the per-domain
sub-modules:

* ``state.py`` — status, finalize, skip, reset
* ``profile.py`` — operator profile choice
* ``hardware.py`` — hardware check + refresh
* ``display.py`` — display options, install, calibrate
* ``cloud.py`` — cloudflare tunnel + cloud posture + reboot + log stream
* ``apply.py`` — batch /apply + snapshot/rollback
* ``_common.py`` — shared constants + helpers
* ``_models.py`` — shared request/response models
"""

from __future__ import annotations

from fastapi import APIRouter

from . import apply as _apply_mod
from . import cloud as _cloud_mod
from . import display as _display_mod
from . import hardware as _hardware_mod
from . import profile as _profile_mod
from . import state as _state_mod

router = APIRouter(prefix="/v1/setup", tags=["setup"])
router.include_router(_state_mod.router)
router.include_router(_profile_mod.router)
router.include_router(_hardware_mod.router)
router.include_router(_display_mod.router)
router.include_router(_cloud_mod.router)
router.include_router(_apply_mod.router)

__all__ = ["router"]
