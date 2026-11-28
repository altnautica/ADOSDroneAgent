"""``ados plugin`` CLI subcommand tree.

The lifecycle commands (``list``, ``info``, ``install``, ``enable``,
``disable``, ``remove``, ``perms``, ``pin``, ``unpin``, ``auto-update``)
drive the native plugin lifecycle over the local control surface
(``/api/plugins``); the agent owns plugin state, units and signature checks.
``logs`` reads the plugin log files, and ``lint``, ``test``, ``sign`` and
``keygen`` are local developer tools.

Output is human-readable by default; ``--json`` switches to a machine
envelope ``{"ok": bool, "code": int, "kind": str, "data": ...}``.

Exit code map:

* 0 success
* 1 generic failure
* 2 manifest invalid
* 3 signature invalid
* 4 permission denied (capability change)
* 5 plugin not found
* 6 wrong state
* 7 resource limit
* 8 compatibility failed
"""

from __future__ import annotations

from ados.cli import _plugin_dev, _plugin_manage, _plugin_runtime, _plugin_sign
from ados.cli._plugin_common import plugin_group

# The subcommands live in these sibling modules; importing them registers each
# one on ``plugin_group``.
_SUBCOMMAND_MODULES = (_plugin_dev, _plugin_manage, _plugin_runtime, _plugin_sign)

__all__ = ["plugin_group"]
