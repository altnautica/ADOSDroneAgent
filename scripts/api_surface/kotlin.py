"""Android (Kotlin) path literal rewriting and verb inference."""

from __future__ import annotations

import re

from api_surface.patterns import (
    INTERPOLATION,
    KOTLIN_CALL,
    KOTLIN_CONST,
    KOTLIN_PATH,
    KOTLIN_PATH_HELPER,
    KOTLIN_PREV_VERB,
    KOTLIN_REF,
    KOTLIN_STRING,
)


def kotlin_paths(lines: list[str]) -> list[str]:
    """``lines`` with every relative agent-path string made slash-led.

    A file-local path-prefix helper's declaration is blanked (it is no call
    site) and each ``${helper(...)}`` use is replaced by the helper's body, so
    the caller's full path is resolved.
    """
    consts = {m.group(1): m.group(2) for line in lines for m in KOTLIN_CONST.finditer(line)}

    def expand(ref: re.Match[str]) -> str:
        return consts.get(ref.group(1) or ref.group(2), ref.group(0))

    def brace(ref: re.Match[str]) -> str:
        return "${" + ref.group(2) + "}" if ref.group(2) else ref.group(0)

    def is_path(body: str) -> bool:
        return bool(KOTLIN_PATH.match(INTERPOLATION.sub("{}", KOTLIN_REF.sub(expand, body))))

    def rewrite(s: re.Match[str]) -> str:
        body = KOTLIN_REF.sub(expand, s.group(1))
        if not KOTLIN_PATH.match(INTERPOLATION.sub("{}", body)):
            return s.group(0)
        return '"/' + KOTLIN_REF.sub(brace, body) + '"'

    helpers: dict[str, str] = {}
    declarations: set[int] = set()
    for i, line in enumerate(lines):
        m = KOTLIN_PATH_HELPER.search(line)
        if not m:
            continue
        j, rest = i, m.group(2).strip()
        if not rest and i + 1 < len(lines):
            j, rest = i + 1, lines[i + 1].strip()
        s = KOTLIN_STRING.fullmatch(rest)
        if s and is_path(s.group(1)):
            helpers[m.group(1)] = s.group(1)
            declarations.add(j)

    if helpers:
        use = re.compile(r"\$\{(" + "|".join(helpers) + r")\([^{}]*\)\}")
        lines = [
            "" if i in declarations else use.sub(lambda u: helpers[u.group(1)], line)
            for i, line in enumerate(lines)
        ]
    return [KOTLIN_STRING.sub(rewrite, line) for line in lines]


def kotlin_method(before: str, lines: list[str], lineno: int) -> str | None:
    """The verb a Kotlin helper call implies for the path that follows, or None."""
    m = KOTLIN_CALL.search(before)
    if m:
        return "GET" if m.group(1) == "bytes" else m.group(1).upper()
    if before.strip() == '"' and lineno >= 2:
        p = KOTLIN_PREV_VERB.match(lines[lineno - 2])
        if p:
            return p.group(1)
    return None
