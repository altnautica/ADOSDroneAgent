"""Centralized filesystem path constants for ADOS Drone Agent.

All on-disk locations the agent reads from or writes to are declared
here. Other modules import these constants instead of hardcoding string
literals so that runtime layout changes can be made in one place.

Three top-level directories are used:

* ``/run/ados/``  runtime sockets, pid files, ephemeral live state.
* ``/etc/ados/``  persistent configuration written by the operator,
  installer, or pairing flow.
* ``/var/ados/``  persistent agent-owned data such as recordings, OTA
  state, logs, and downloaded assets.

This module is a leaf: it imports nothing from other ``ados.*``
modules and is safe to import from anywhere.

Base-directory resolution
-------------------------
The three top-level bases resolve through :func:`_run_base`, :func:`_etc_base`,
and :func:`_var_base`. On Linux with no environment override they are the fixed
FHS paths above, unchanged. Two things shift them:

* an explicit ``ADOS_RUN_DIR`` / ``ADOS_ETC_DIR`` / ``ADOS_VAR_DIR`` override
  (the same variables the Rust services read), and
* macOS, where the agent runs rootless under ``$HOME/.ados`` (the layout the
  installer's ``macos.rs`` writes), so the CLI (``ados logs`` / ``status`` /
  ``pair`` / ``unpair``) resolves the per-user paths without the operator
  exporting anything.

``PAIRING_JSON`` and ``INSTALL_RESULT`` additionally honour their own
``ADOS_PAIRING_JSON`` / ``ADOS_INSTALL_RESULT`` overrides (the exact variables
the workstation daemons are launched with).
"""

import os
import platform
from pathlib import Path

_IS_MACOS = platform.system() == "Darwin"


def _ados_home() -> Path:
    """The rootless per-user install root used on macOS (``$HOME/.ados``).

    Mirrors the installer's ``macos.rs`` layout. Honours ``ADOS_HOME`` when the
    workstation daemons exported it; otherwise ``$HOME/.ados``. Unused on Linux,
    where the FHS bases below are the default.
    """
    override = os.environ.get("ADOS_HOME")
    if override:
        return Path(override)
    home = os.environ.get("HOME") or str(Path.home())
    return Path(home) / ".ados"


def _run_base() -> Path:
    """Runtime dir: ``ADOS_RUN_DIR`` override, else ``~/.ados/run`` on macOS, else
    the Linux FHS ``/run/ados`` (Linux default unchanged)."""
    override = os.environ.get("ADOS_RUN_DIR")
    if override:
        return Path(override)
    return _ados_home() / "run" if _IS_MACOS else Path("/run/ados")


def _etc_base() -> Path:
    """Config/identity dir: ``ADOS_ETC_DIR`` override, else ``~/.ados`` on macOS
    (the installer writes ``config.yaml`` / ``pairing.json`` / ``device-id`` /
    ``profile.conf`` directly under ``~/.ados``), else ``/etc/ados`` (Linux
    default unchanged)."""
    override = os.environ.get("ADOS_ETC_DIR")
    if override:
        return Path(override)
    return _ados_home() if _IS_MACOS else Path("/etc/ados")


def _var_base() -> Path:
    """Agent-owned data dir: ``ADOS_VAR_DIR`` override, else ``~/.ados/var`` on
    macOS, else the Linux FHS ``/var/ados`` (Linux default unchanged)."""
    override = os.environ.get("ADOS_VAR_DIR")
    if override:
        return Path(override)
    return _ados_home() / "var" if _IS_MACOS else Path("/var/ados")


def _lib_base() -> Path:
    """Install-orchestration dir: ``ADOS_LIB_DIR`` override, else ``~/.ados`` on
    macOS (where ``installer/macos.rs`` records the install result beside
    ``config.yaml``), else the Linux FHS ``/var/lib/ados`` (Linux default
    unchanged, and the same literal ``ados-installer``'s ``env.rs`` STATE_DIR
    carries)."""
    override = os.environ.get("ADOS_LIB_DIR")
    if override:
        return Path(override)
    return _ados_home() if _IS_MACOS else Path("/var/lib/ados")


# ---------------------------------------------------------------------------
# Runtime directory: /run/ados/
# Sockets, pid files, ephemeral state. Wiped on reboot by tmpfs.
# ---------------------------------------------------------------------------

ADOS_RUN_DIR = _run_base()

# The config reader/writer flock. Not the config file's own path: an flock on
# the file itself would be held across an `os.replace`, which swaps the inode
# out from under it. A separate, never-replaced lock file on tmpfs is what the
# native writers already serialise on (`bind::CONFIG_LOCK_PATH`), so this must
# resolve to the same `/run/ados/config.yaml.lock` on Linux.
CONFIG_LOCK = ADOS_RUN_DIR / "config.yaml.lock"

# Ingest socket for the local logging and telemetry store. The store's
# writer process binds this; every producer (the native services and this
# Python agent) connects and ships length-prefixed msgpack frames. The
# socket is absent when the store is not installed or not yet started,
# which is the normal state on a fresh box: producers degrade to their
# secondary sink (stderr/journald) and retry the connection on a backoff.
LOGD_INGEST_SOCK = ADOS_RUN_DIR / "logd.sock"

# Query socket for the local logging and telemetry store. The store binds
# this trusted local plane (0o660, tmpfs) and serves the read API on it with
# no auth — anything on-box that can open the socket is already inside the
# trust boundary. The `ados logs` CLI prefers it because it answers even when
# the HTTP front on :8080 is down. Absent until the store is installed and
# started.
LOGD_QUERY_SOCK = ADOS_RUN_DIR / "logd-query.sock"

# Live wfb-ng radio stats snapshot (rssi, snr, packets, fec, bitrate).
# Written ~once per second by whichever wfb manager owns the radio:
# WfbManager on the drone profile, WfbRxManager on the GS profile.
# Read by the HTTP front, the OLED dashboard tile and the LCD link
# stats page.
WFB_STATS_JSON = ADOS_RUN_DIR / "wfb-stats.json"

# ---------------------------------------------------------------------------
# Config directory: /etc/ados/
# Persistent operator-owned configuration. Written by the installer,
# the pairing flow, and the REST API.
# ---------------------------------------------------------------------------

ADOS_ETC_DIR = _etc_base()

# Top-level config + identity
CONFIG_YAML = ADOS_ETC_DIR / "config.yaml"
DEVICE_ID_PATH = ADOS_ETC_DIR / "device-id"
# The pairing document. Honours ``ADOS_PAIRING_JSON`` (the exact variable the
# workstation daemons are launched with) first, so the CLI reads the same file
# the control surface writes; else it lands beside the other identity files.
PAIRING_JSON = (
    Path(os.environ["ADOS_PAIRING_JSON"])
    if os.environ.get("ADOS_PAIRING_JSON")
    else ADOS_ETC_DIR / "pairing.json"
)
PROFILE_CONF = ADOS_ETC_DIR / "profile.conf"
AP_PASSPHRASE_PATH = ADOS_ETC_DIR / "ap-passphrase"
# The passphrase of the operator's own Wi-Fi router, which the fleet's drones join.
FLEET_ROUTER_PASSPHRASE_PATH = ADOS_ETC_DIR / "fleet-router-passphrase"
# Stable-MAC pin verdicts per USB WiFi adapter. Written by the installer's
# mac-pin step and the supervisor reconciler (``ados-macpin``); read by the
# CLI, the cloud heartbeat and the config migrator that rekeys overrides.
MAC_PINS_STATE_PATH = ADOS_ETC_DIR / "mac-pins.state"

# Secret material written by setup flows. Files under this directory should
# be created with owner-only permissions and must never be returned by APIs.
SECRETS_DIR = ADOS_ETC_DIR / "secrets"
CLOUDFLARE_TUNNEL_TOKEN_PATH = SECRETS_DIR / "cloudflare-tunnel-token"

# Ground-station side-files (legacy + active migrations)
GS_UI_JSON = ADOS_ETC_DIR / "ground-station-ui.json"

# Plugins
PLUGIN_RUN_DIR = ADOS_RUN_DIR / "plugins"
# A plugin's host socket lives alone in its own directory under PLUGIN_RUN_DIR
# (``<PLUGIN_RUN_DIR>/<id>/host.sock``): that directory is the one path under
# the agent run dir the plugin's unit binds back into its mount namespace.
PLUGIN_SOCKET_NAME = "host.sock"

# Mesh
MESH_DIR = ADOS_ETC_DIR / "mesh"
MESH_PSK_PATH = MESH_DIR / "psk.key"
MESH_ROLE_PATH = MESH_DIR / "role"

# WFB-ng key material
WFB_KEY_DIR = ADOS_ETC_DIR / "wfb"
# The shared radio keys the bind writes where wfb-ng itself reads them. The
# swarm bus and the presence beacon derive the fleet and beacon keys from the
# drone key, so a factory reset must remove both.
WFB_BIND_DRONE_KEY_PATH = Path("/etc/drone.key")
WFB_BIND_GS_KEY_PATH = Path("/etc/gs.key")

# ---------------------------------------------------------------------------
# Data directory: /var/ados/
# Agent-owned persistent data. Recordings, OTA state, logs, downloads.
# ---------------------------------------------------------------------------

ADOS_VAR_DIR = _var_base()

# Recordings + media
RECORDINGS_DIR = ADOS_VAR_DIR / "recordings"
# The flight log database and its write-ahead files (native `ados-logd`).
LOG_STORE_DIR = ADOS_VAR_DIR / "logd"

# Persistent state files (setup wizard, hardware snapshot, etc.)
STATE_DIR = ADOS_VAR_DIR / "state"
SETUP_STATE_DIR = ADOS_VAR_DIR / "setup"

# Hardware-check snapshot. Written at first-boot, on operator
# Rescan, and on a successful TTL-bounded refresh inside the
# cached runner. Owned by the agent; readable by the GCS.
HARDWARE_STATE_PATH = SETUP_STATE_DIR / "hardware-state.json"

# Plugins (installed bundles, plugin data) and the agent log root. The native plugin
# host owns install state; the runner and the CLI read these.
PLUGINS_INSTALL_DIR = ADOS_VAR_DIR / "plugins"
PLUGIN_DATA_DIR = ADOS_VAR_DIR / "plugin-data"
ADOS_LOG_DIR = Path("/var/log/ados")

# Install-result record. Written atomically by the install pipeline with the
# outcome of the last install/upgrade (status, version, profile, board, kernel
# release, radio-module source, failed and required-failure step lists). The
# heartbeat surfaces install health so the GCS can flag a degraded or failed
# install without an SSH session. Absent on older installs. Honours
# ``ADOS_INSTALL_RESULT`` (the variable the workstation daemons + Linux env file
# carry); default is the Linux FHS path, or ``~/.ados/install-result.json`` on
# macOS (where the installer records it).
# The operator audit trail: an append-only, newline-delimited record of the
# decisions that persist (a regulatory posture, a plugin capability grant, a pair
# transition, a sandbox rule enforced). Written by `ados.core.audit`; budgeted,
# trimmed and rendered by the supervisor's disk janitor + `ados diag`, which
# constrain only that it is append-only and newline-delimited.
AUDIT_LOG = ADOS_VAR_DIR / "audit.jsonl"

INSTALL_RESULT = (
    Path(os.environ["ADOS_INSTALL_RESULT"])
    if os.environ.get("ADOS_INSTALL_RESULT")
    else _lib_base() / "install-result.json"
)

# Per-step ``<name>.done`` markers the install pipeline drops so an interrupted
# run can resume. `ados install --status` reads them to show done vs missing.
# Aligned with ``crates/ados-installer/src/env.rs``'s ``CHECKPOINT_DIR``; the
# Rust side keeps the Linux literal because the installer only ever runs on a
# target, while this constant also has to resolve on a macOS workstation.
INSTALL_CHECKPOINT_DIR = (
    Path(os.environ["ADOS_INSTALL_CHECKPOINT_DIR"])
    if os.environ.get("ADOS_INSTALL_CHECKPOINT_DIR")
    else _lib_base() / "install-checkpoints"
)


# ---------------------------------------------------------------------------
# Factory reset — the canonical credential set
# ---------------------------------------------------------------------------

# Standing credentials a factory reset MUST destroy.
#
# Factory reset is what an operator runs before handing a unit to somebody
# else, so anything left behind is access the previous holder keeps. Each of
# these is a credential in its own right, not a cache of one:
#
#   pairing.json        the API key the data plane accepts
#   dashboard-pin.json  mints dashboard sessions
#   mcp-token.json      a scoped bearer token the auth edge accepts in place
#                       of the API key
#   secrets/            cloudflare tunnel token, setup token
#   ap-passphrase       the access point's WPA2 key
#   fleet-router-passphrase  the operator's own Wi-Fi router's
#   wfb/                the radio keypair, which is the fleet's join gate
#   certs/              TLS material
#
# Identity and configuration, also destroyed:
#
#   device-id      the unit's identity. A factory reset means the box comes
#                  back indistinguishable from a freshly flashed one, so the
#                  identity goes too. It reappears in the GCS as a new device
#                  and has to be added again — that is the intended reading of
#                  "factory reset", and the safest default before handing the
#                  hardware to somebody else.
#   config.yaml    operator configuration; regenerates from defaults.
#   /var/log/ados  operational history from the previous holder.
#   /var/ados/logd the flight log database, the same history in full.
#
# A reset also deletes every saved Wi-Fi network and logs the node out of its
# tailnet. Those live in NetworkManager and Tailscale, not in a file here.
#
# Deliberately NOT reset:
#
#   profile.conf   holds `profile`, `channel` and `version` — what this
#                  hardware IS, not who it belongs to. It is 0644 and carries
#                  no secret. Removing it strips the profile marker, and a
#                  later bare upgrade then reprofiles the box, which has
#                  already cost one rig a full reflash.
#
# Both the shell script and the API path consume this list, and a test asserts
# they agree: the three implementations diverged in the first place because
# each carried its own copy, and the shell script was already erasing identity
# while the API path preserved it.

DASHBOARD_PIN_PATH = ADOS_ETC_DIR / "dashboard-pin.json"
MCP_TOKEN_PATH = ADOS_ETC_DIR / "mcp-token.json"
# The signing key the agent holds for its own MAVLink frames (router: `signing.rs`).
MAVLINK_SIGNING_KEY_PATH = ADOS_ETC_DIR / "mavlink-signing.key"
WFB_KEY_DIR = ADOS_ETC_DIR / "wfb"
CERTS_DIR = ADOS_ETC_DIR / "certs"
SETUP_COMPLETE_PATH = _lib_base() / "setup-complete"

# The fleet over a hotspot. On a ground station: its drones with their keys, and
# the live join invite. On a drone: the join file it holds, the key it registered
# and the fleet it belongs to.
FLEET_REGISTRY_PATH = _lib_base() / "fleet.json"
FLEET_INVITE_PATH = _lib_base() / "fleet-invite.json"
FLEET_JOIN_FILE_PATH = ADOS_ETC_DIR / "fleet-join.json"
FLEET_JOIN_KEY_PATH = ADOS_ETC_DIR / "fleet-join.key"
FLEET_MEMBERSHIP_PATH = ADOS_ETC_DIR / "fleet-membership.json"

# Ledger of completed one-shot config cleanups. Lives in the
# install-orchestration dir because the migration pass is an installer step,
# and must survive a reboot: a one-shot that forgets it ran would re-apply on
# every pass, and a cleanup that removes an operator's recorded value is only
# correct the first time. Distinct from the idempotent shape normalisers,
# which need no ledger because re-running them is a no-op by construction.
CONFIG_MIGRATIONS_PATH = _lib_base() / "config-migrations.json"

#: Files a factory reset unlinks. Credentials first, so an interrupted run has
#: already destroyed what grants access rather than only what identifies the box.
FACTORY_RESET_FILES: tuple[Path, ...] = (
    PAIRING_JSON,
    DASHBOARD_PIN_PATH,
    MCP_TOKEN_PATH,
    MAVLINK_SIGNING_KEY_PATH,
    AP_PASSPHRASE_PATH,
    FLEET_ROUTER_PASSPHRASE_PATH,
    WFB_BIND_DRONE_KEY_PATH,
    WFB_BIND_GS_KEY_PATH,
    FLEET_REGISTRY_PATH,
    FLEET_INVITE_PATH,
    FLEET_JOIN_FILE_PATH,
    FLEET_JOIN_KEY_PATH,
    FLEET_MEMBERSHIP_PATH,
    SETUP_COMPLETE_PATH,
    # Identity and configuration, after the credentials.
    DEVICE_ID_PATH,
    CONFIG_YAML,
)

#: Directories a factory reset empties.
FACTORY_RESET_DIRS: tuple[Path, ...] = (
    SECRETS_DIR,
    MESH_DIR,
    WFB_KEY_DIR,
    CERTS_DIR,
    ADOS_LOG_DIR,
    LOG_STORE_DIR,
)
