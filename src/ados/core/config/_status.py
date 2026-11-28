"""The ``config-status`` sidecar for a Python service.

Same contract the native services publish through
``ados_config::write_config_status`` (``config-status-<service>.json`` in the
run dir, registry id ``config-status``): ``{version, service, error,
generated_at_ms}``, ``error`` null when the config loaded clean. The cloud
heartbeat folds every non-null ``error`` into the fleet Health view, so a value
:func:`ados.core.config.load_config` had to reset to its default shows there
instead of only in the journal.
"""

from __future__ import annotations

import logging
import time
from pathlib import Path

from ados.core._contracts_generated import SIDECAR_VERSIONS
from ados.core.atomic import atomic_write_json


def status_path(run_dir: Path, service: str) -> Path:
    return run_dir / f"config-status-{service}.json"


def publish_config_status(run_dir: Path, service: str, errors: list[str]) -> None:
    """Write ``service``'s config-status sidecar: the reset values joined into
    one ``error``, or ``null`` when there are none. Best effort: a run dir that
    cannot be written is logged and never stops the service."""
    body = {
        "version": SIDECAR_VERSIONS["config-status"],
        "service": service,
        "error": "; ".join(errors) if errors else None,
        "generated_at_ms": int(time.time() * 1000),
    }
    try:
        atomic_write_json(status_path(run_dir, service), body, mode=0o644, indent=None)
    except OSError as exc:
        logging.getLogger("ados.core.config").warning(
            "could not publish config-status sidecar for %s: %s", service, exc
        )
