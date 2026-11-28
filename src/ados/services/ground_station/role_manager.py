"""Ground-station mesh role: the sentinel reader.

A ground-station node runs one of three roles:

- `direct`: single-node RX (the `ados-wfb-rx` receive plane).
- `relay`: forwards WFB fragments to a receiver over batman-adv.
- `receiver`: aggregates fragments from the local NIC plus remote relays,
  FEC-combines them and feeds the mediamtx-gs pipeline.

The supervisor owns every role transition: it stops and starts the role's
systemd units, flips the `/etc/ados/mesh/role` sentinel and publishes the
`role_changed` mesh event. This module only reads the sentinel.
"""

from __future__ import annotations

from ados.core.paths import MESH_ROLE_PATH

ROLE_FILE = MESH_ROLE_PATH
VALID_ROLES: tuple[str, ...] = ("direct", "relay", "receiver")


def get_current_role() -> str:
    """Read the on-disk role sentinel.

    Falls back to `direct` if the sentinel is missing, unreadable, or
    contains an unknown value. This keeps boot-time behavior safe on
    a fresh install.
    """
    try:
        if ROLE_FILE.is_file():
            value = ROLE_FILE.read_text(encoding="utf-8").strip()
            if value in VALID_ROLES:
                return value
    except OSError:
        pass
    return "direct"
