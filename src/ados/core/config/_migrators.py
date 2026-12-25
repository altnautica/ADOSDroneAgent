"""Legacy config normalisers — pure, in-memory, and side-effect free.

Every function here takes the raw mapping loaded from ``config.yaml``,
mutates it in place to the current shape, and reports whether it changed
anything. **None of them touches the disk**, and that is the point.

These used to write. Each one, on a hit, serialised the whole merged
mapping back over ``/etc/ados/config.yaml`` with a tmp-write and an
``os.replace``, from inside ``load_config()`` — which every one of the
node's units calls on its own startup path, concurrently, with no lock,
against the one file that carries the radio pairing key, the profile and
the role. The native writers take ``/run/ados/config.yaml.lock``; a lock
only one side takes protects nobody.

Splitting the normalisation from the persistence fixes both halves at once:

* the read path applies the current shape in memory, so an un-migrated
  node behaves correctly without writing anything;
* :mod:`ados.core.config.maintenance` persists the same result once, off
  the startup path, under the lock, re-reading the file inside it.

Each normaliser checks its **destination** before its **source**, so a
node that has already been migrated does no file I/O at all. That matters
because the legacy side files are deliberately preserved on disk for
rollback, so "already migrated" is the steady state, not a rare one.
"""

from __future__ import annotations

import json
import re
from collections.abc import Callable
from pathlib import Path
from typing import Any

from ados.core.paths import GS_UI_JSON, MAC_PINS_STATE_PATH

_LEGACY_GS_UI_PATH = GS_UI_JSON
_GS_UI_KEYS = ("oled", "buttons", "screens")

# An override key already in a stable form: a bare ``vvvv:pppp`` USB id (the
# whole model) or an adapter key ``vvvv:pppp@<usb path>``.
_VIDPID_KEY = re.compile(r"^[0-9a-f]{4}:[0-9a-f]{4}$")


def _read_legacy_gs_ui() -> dict[str, Any] | None:
    """Parse the legacy ground-station-ui side file, or ``None``."""
    try:
        if not _LEGACY_GS_UI_PATH.is_file():
            return None
        data = json.loads(_LEGACY_GS_UI_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def _read_mac_pins_state() -> dict[str, Any] | None:
    """Parse the stable-MAC pin state file, or ``None``."""
    try:
        if not MAC_PINS_STATE_PATH.is_file():
            return None
        data = json.loads(MAC_PINS_STATE_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def _section(raw: dict[str, Any], key: str) -> dict[str, Any]:
    """Return ``raw[key]`` as a dict, replacing a non-dict with a fresh one.

    Not created in ``raw`` unless the caller stores it back, so a
    normaliser that decides against a change leaves no empty section
    behind for the maintenance pass to persist.
    """
    value = raw.get(key)
    return value if isinstance(value, dict) else {}


def apply_share_uplink_from_legacy_json(raw: dict[str, Any]) -> bool:
    """Pull ``share_uplink`` out of the legacy ground-station-ui side file.

    A value already present under ``ground_station`` wins and is never
    overwritten, so this is a backfill, not a sync.
    """
    gs_section = _section(raw, "ground_station")
    if "share_uplink" in gs_section:
        return False

    legacy = _read_legacy_gs_ui()
    if legacy is None or "share_uplink" not in legacy:
        return False

    gs_section["share_uplink"] = bool(legacy.get("share_uplink", False))
    raw["ground_station"] = gs_section
    return True


def apply_gs_ui_from_legacy_json(raw: dict[str, Any]) -> bool:
    """Pull oled/buttons/screens out of the legacy side file.

    Per key: a key already present under ``ground_station.ui`` wins.
    """
    gs_section = _section(raw, "ground_station")
    ui_section = _section(gs_section, "ui")
    if all(key in ui_section for key in _GS_UI_KEYS):
        return False

    legacy = _read_legacy_gs_ui()
    if legacy is None:
        return False

    changed = False
    for key in _GS_UI_KEYS:
        if key in ui_section:
            continue
        legacy_value = legacy.get(key)
        if isinstance(legacy_value, dict):
            ui_section[key] = legacy_value
            changed = True

    if not changed:
        return False

    gs_section["ui"] = ui_section
    raw["ground_station"] = gs_section
    return True


def apply_api_from_scripting(raw: dict[str, Any]) -> bool:
    """Move the Mission Control URL out of the legacy ``scripting`` block.

    It used to live at ``scripting.mission_control_url`` and now lives at
    ``api.mission_control_url``. A value already present under ``api`` wins.
    """
    legacy = raw.get("scripting")
    if not isinstance(legacy, dict):
        return False
    legacy_mc_url = legacy.get("mission_control_url")
    api_section = _section(raw, "api")
    if legacy_mc_url is None or "mission_control_url" in api_section:
        return False
    api_section["mission_control_url"] = legacy_mc_url
    raw["api"] = api_section
    return True


def apply_ws_proxy_enforce_default(raw: dict[str, Any]) -> bool:
    """Drop a persisted ``mavlink.ws_proxy_enforce_auth: false``.

    The MAVLink WebSocket proxy used to log an unauthorized connection and
    serve it anyway, and that posture was the shipped default. Every node
    written while it was has ``false`` recorded in its own config file, so
    changing the default in code changes nothing on any of them: an
    explicit value wins over a default, which is the whole point of an
    explicit value. Proven on a bench node, where the proxy reported
    ``enforce_auth=false admitted=true`` while running a build whose
    default was ``true``.

    So the recorded value is removed rather than rewritten. Removing it
    lets the node follow the shipped posture now and in future, where
    writing ``true`` would freeze today's answer into the file and
    reproduce this same problem the next time the default moves.

    **This is a one-shot cleanup, not a normalisation, and the difference
    is load-bearing.** Removing a recorded ``false`` is only correct for a
    value some older build wrote. A ``false`` an operator sets *after* the
    cleanup has run is a deliberate opt-out — a node with a third-party
    client that cannot present a credential needs it — and re-applying
    this would silently override it on every read, forever. So it runs
    once per node, gated on the ledger in
    :mod:`ados.core.config.maintenance`, and never on the read path.
    """
    mav = raw.get("mavlink")
    if not isinstance(mav, dict) or mav.get("ws_proxy_enforce_auth") is not False:
        return False
    mav.pop("ws_proxy_enforce_auth", None)
    return True


def apply_raw_proxy_enforce_default(raw: dict[str, Any]) -> bool:
    """Drop a persisted ``mavlink.raw_proxy_enforce_auth: false``.

    The raw TCP/UDP MAVLink proxies used to serve an unauthorized LAN peer
    on an unpaired node, and ``false`` was the shipped default, so every
    node written while it was carries ``false`` in its own config file and
    would keep serving the whole LAN after the default moved to ``true``.
    Removed rather than rewritten, and one-shot, for the same reasons as
    :func:`apply_ws_proxy_enforce_default`: a ``false`` an operator records
    after the cleanup is a deliberate opt-out.
    """
    mav = raw.get("mavlink")
    if not isinstance(mav, dict) or mav.get("raw_proxy_enforce_auth") is not False:
        return False
    mav.pop("raw_proxy_enforce_auth", None)
    return True


# The `security` sub-blocks older builds wrote for TLS and WireGuard. No server
# or tunnel ever read them, so they only suggested a protection the node did
# not have.
_RETIRED_SECURITY_KEYS = ("tls", "wireguard")


def apply_drop_retired_security_blocks(raw: dict[str, Any]) -> bool:
    """Remove the retired ``security.tls`` and ``security.wireguard`` blocks.

    Idempotent: a node without them is left untouched, and the keys no
    longer exist in the schema, so there is no operator value to preserve.
    """
    sec = raw.get("security")
    if not isinstance(sec, dict):
        return False
    removed = [key for key in _RETIRED_SECURITY_KEYS if sec.pop(key, None) is not None]
    return bool(removed)


# The cloud-relay keys older builds wrote: the whole ``server`` block (relay
# posture, backend URLs, MQTT transport, log-export gate), the pairing-backend
# and beacon keys under ``pairing``, and the video relay URL. Nothing reads them
# any more; a node is local-first and reached over the operator's own network.
_RETIRED_PAIRING_KEYS = (
    "convex_url",
    "beacon_interval",
    "beacon_enabled",
    "heartbeat_interval",
)


def apply_drop_retired_cloud_blocks(raw: dict[str, Any]) -> bool:
    """Remove the retired cloud-relay keys.

    Drops ``server``, the cloud keys under ``pairing`` and
    ``video.cloud_relay_url``. Idempotent: a node without them is left
    untouched, and the keys no longer exist in the schema, so there is no
    operator value to preserve.
    """
    removed = raw.pop("server", None) is not None
    pairing = raw.get("pairing")
    if isinstance(pairing, dict):
        for key in _RETIRED_PAIRING_KEYS:
            if key in pairing:
                del pairing[key]
                removed = True
    video = raw.get("video")
    if isinstance(video, dict) and "cloud_relay_url" in video:
        del video["cloud_relay_url"]
        removed = True
    return removed


# Settings that were writable but that no service ever read, by section: the
# compute tier, the HTTP listener address (the native front binds its own port),
# the advert's service type (it is fixed), the swarm role, and the WiFi client
# block, which kept a network password on disk while the node's connections live
# in NetworkManager.
_UNREAD_KEYS: tuple[tuple[str, str], ...] = (
    ("agent", "tier"),
    ("api", "rest"),
    ("network", "wifi_client"),
    ("discovery", "service_type"),
    ("swarm", "role"),
    ("pairing", "state_path"),
)


def apply_drop_unread_keys(raw: dict[str, Any]) -> bool:
    """Remove the recorded settings no service reads.

    Idempotent: the keys are not in the schema, so there is no operator value
    to preserve, and the stored WiFi password leaves the file.
    """
    removed = False
    for section, key in _UNREAD_KEYS:
        block = raw.get(section)
        if isinstance(block, dict) and key in block:
            del block[key]
            removed = True
    return removed


def apply_kiosk_enabled_default(raw: dict[str, Any]) -> bool:
    """Drop a persisted ``ground_station.kiosk.enabled: false``.

    The kiosk used to ignore this key and run on every HDMI ground station,
    while ``false`` was the model default, so a whole-model config write
    recorded ``false`` on nodes whose kiosk was in fact running. Now that the
    kiosk honours the key (default ``true``), that residue would switch the
    screen off. Removed rather than rewritten, and one-shot, for the same
    reasons as :func:`apply_ws_proxy_enforce_default`: a ``false`` an operator
    records after the cleanup turns the kiosk off on purpose.
    """
    gs = raw.get("ground_station")
    kiosk = gs.get("kiosk") if isinstance(gs, dict) else None
    if not isinstance(kiosk, dict) or kiosk.get("enabled") is not False:
        return False
    kiosk.pop("enabled", None)
    return True


def apply_mac_pin_overrides_to_adapter_keys(raw: dict[str, Any]) -> bool:
    """Rekey interface-named MAC overrides to their adapter key.

    ``network.mac_pin.overrides`` used to be keyed by kernel interface name
    (``wlan1``). The reconciler now keys an override by the adapter's stable
    identity, ``<vidpid>@<usb_path>`` (or a bare ``vidpid`` for a whole
    model), because an interface name can flip between boots, so an
    interface-named override is ignored at runtime. The pin state file
    records which adapter each interface name belonged to; this moves each
    override it can resolve to that adapter's key. A key it cannot resolve is
    left as it is. One-shot: after the move, an interface-named key is one an
    operator wrote against the current build.
    """
    network = raw.get("network")
    mac_pin = network.get("mac_pin") if isinstance(network, dict) else None
    overrides = mac_pin.get("overrides") if isinstance(mac_pin, dict) else None
    if not isinstance(overrides, dict):
        return False
    legacy = [
        key
        for key in overrides
        if isinstance(key, str) and "@" not in key and not _VIDPID_KEY.match(key)
    ]
    if not legacy:
        return False

    state = _read_mac_pins_state()
    adapters = state.get("adapters") if state is not None else None
    if not isinstance(adapters, list):
        return False
    by_name: dict[str, str] = {}
    for entry in adapters:
        if not isinstance(entry, dict):
            continue
        name, vidpid, usb_path = (
            entry.get("name"), entry.get("vidpid"), entry.get("usb_path")
        )
        if (
            isinstance(name, str)
            and isinstance(vidpid, str) and vidpid
            and isinstance(usb_path, str) and usb_path
        ):
            by_name.setdefault(name, f"{vidpid}@{usb_path}")

    moved = False
    for old in legacy:
        new = by_name.get(old)
        if new is None or new in overrides:
            continue
        overrides[new] = overrides.pop(old)
        moved = True
    return moved


Migration = Callable[[dict[str, Any]], bool]

# Idempotent shape translations. Each backfills a destination from a legacy
# source and lets an existing destination win, so applying it twice is a
# no-op and applying it on the read path is free of consequence. These run
# on both the read path and the maintenance pass, from this one list, so the
# two can never drift into applying different sets.
NORMALISERS: tuple[tuple[str, Migration], ...] = (
    ("share_uplink_from_legacy_json", apply_share_uplink_from_legacy_json),
    ("gs_ui_from_legacy_json", apply_gs_ui_from_legacy_json),
    ("api_from_scripting", apply_api_from_scripting),
    ("drop_retired_security_blocks", apply_drop_retired_security_blocks),
    ("drop_retired_cloud_blocks", apply_drop_retired_cloud_blocks),
    ("drop_unread_keys", apply_drop_unread_keys),
)

# One-shot cleanups. These *remove* a recorded value, which is only correct
# the first time — after that, the same value means something different
# (an operator said it, not an old build). Run by the maintenance pass only,
# once per node, recorded in a persistent ledger. Never on the read path.
ONE_SHOTS: tuple[tuple[str, Migration], ...] = (
    ("ws_proxy_enforce_default", apply_ws_proxy_enforce_default),
    ("raw_proxy_enforce_default", apply_raw_proxy_enforce_default),
    ("kiosk_enabled_default", apply_kiosk_enabled_default),
    ("mac_pin_overrides_adapter_keys", apply_mac_pin_overrides_to_adapter_keys),
)

ALL_MIGRATION_IDS: tuple[str, ...] = tuple(
    name for name, _ in (*NORMALISERS, *ONE_SHOTS)
)


def apply_migrations(raw: dict[str, Any]) -> list[str]:
    """Bring ``raw`` to the current shape in place; return what changed.

    Normalisers only — this is what the read path runs, and the read path
    must not apply a one-shot cleanup.
    """
    return [name for name, fn in NORMALISERS if fn(raw)]


def apply_one_shots(raw: dict[str, Any], completed: set[str]) -> list[str]:
    """Apply the one-shot cleanups not already recorded in ``completed``."""
    return [
        name for name, fn in ONE_SHOTS if name not in completed and fn(raw)
    ]


def legacy_gs_ui_path() -> Path:
    """The legacy side file, for operator-facing reporting."""
    return _LEGACY_GS_UI_PATH


def _deep_merge(base: dict[str, Any], override: dict[str, Any]) -> dict[str, Any]:
    """Merge override into base recursively."""
    merged = base.copy()
    for key, val in override.items():
        if key in merged and isinstance(merged[key], dict) and isinstance(val, dict):
            merged[key] = _deep_merge(merged[key], val)
        else:
            merged[key] = val
    return merged
