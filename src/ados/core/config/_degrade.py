"""Validate a config document without letting one bad value stop the node.

``config.yaml`` is edited by people and by older agents, and the model's
bounds tighten over time, so a value that was accepted once can sit outside
them now. Every Python unit validates the file at startup; a hard failure there
would keep the API service down over, say, a camera bitrate below the floor.
Instead each refused leaf falls back to its default (the packaged default, or
the model's own), and the refusal is returned so the caller can report it as a
config error. Only a document that still fails after its refused leaves are
reset raises.

The native services read the same file through ``ados_config::schema``
``load_slice``, which deserializes the typed slice without applying the
schema's numeric bounds, so an out-of-range value never stops them either.
"""

from __future__ import annotations

import copy
import json
from collections.abc import Sequence
from typing import Any, TypeVar

from pydantic import BaseModel, ValidationError

M = TypeVar("M", bound=BaseModel)

#: Passes over the document before a still-failing one is a hard error. Each
#: pass resets every leaf the previous validation refused, so one pass is the
#: normal case; the rest absorb a reset that exposed a dependent check.
_MAX_PASSES = 4


def _leaf_path(doc: dict[str, Any], loc: Sequence[int | str]) -> list[str] | None:
    """The longest prefix of ``loc`` that names keys present in ``doc``.

    Pydantic appends type tags to some locations (a union branch, a validator
    name); those never name a key, so the walk stops at the last real key.
    """
    path: list[str] = []
    node: Any = doc
    for part in loc:
        if not isinstance(part, str) or not isinstance(node, dict) or part not in node:
            break
        path.append(part)
        node = node[part]
    return path or None


def _reset(doc: dict[str, Any], path: list[str], defaults: dict[str, Any]) -> None:
    """Put the leaf at ``path`` back to its packaged default, or drop it so the
    model's own default applies."""
    parent: Any = doc
    for part in path[:-1]:
        parent = parent[part]
    default: Any = defaults
    for part in path:
        if not isinstance(default, dict) or part not in default:
            del parent[path[-1]]
            return
        default = default[part]
    parent[path[-1]] = copy.deepcopy(default)


def _describe(path: list[str], err: dict[str, Any]) -> str:
    try:
        got = json.dumps(err.get("input"), default=str)
    except (TypeError, ValueError):
        got = repr(err.get("input"))
    return f"{'.'.join(path)}: {err.get('msg', 'invalid')} (got {got}); using the default"


def validate_degrading(model: type[M], doc: dict[str, Any], defaults: dict[str, Any]) -> tuple[M, list[str]]:
    """Validate ``doc`` as ``model``, resetting each refused leaf to its default.

    Returns the model and one message per reset leaf (empty when the document
    was valid). ``doc`` is modified in place.
    """
    errors: list[str] = []
    last: ValidationError | None = None
    for _ in range(_MAX_PASSES):
        try:
            return model(**doc), errors
        except ValidationError as exc:
            last = exc
            refused: dict[tuple[str, ...], dict[str, Any]] = {}
            for err in exc.errors():
                path = _leaf_path(doc, err["loc"])
                if path is not None:
                    refused.setdefault(tuple(path), dict(err))
            if not refused:
                raise
            for path, err in sorted(refused.items()):
                # A leaf under a section that is itself reset goes with it.
                if any(path[:n] in refused for n in range(1, len(path))):
                    continue
                errors.append(_describe(list(path), err))
                _reset(doc, list(path), defaults)
    assert last is not None
    raise last
