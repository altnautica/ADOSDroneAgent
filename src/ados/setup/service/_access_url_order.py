"""Ordering and de-duplication of the setup access URLs.

The composer in ``_access_urls`` builds the list; these helpers drop
duplicates, sort it so a reachable address leads, and set the ``primary``
flag.
"""

from __future__ import annotations

from ados.setup.models import SetupAccessUrl


def _dedupe_urls(urls: list[SetupAccessUrl]) -> list[SetupAccessUrl]:
    seen: set[str] = set()
    unique: list[SetupAccessUrl] = []
    for item in urls:
        if item.url in seen:
            continue
        seen.add(item.url)
        unique.append(item)
    return unique


def _url_host(url: str) -> str:
    """Return the lowercased host of a URL, sans scheme, port, and path."""
    rest = url.split("://", 1)[-1]
    hostport = rest.split("/", 1)[0]
    host = hostport.rsplit(":", 1)[0] if ":" in hostport else hostport
    return host.strip().lower()


def _is_localhost_url(url: str) -> bool:
    """True when the URL points at the loopback interface (unreachable from
    any other machine on the LAN)."""
    host = _url_host(url)
    return host in ("localhost", "127.0.0.1") or host.startswith("127.")


# Sort priority for setup URLs by source. Lower sorts earlier, so the mDNS
# ``.local`` name leads, then per-NIC LAN IPs, then the hotspot / USB / tunnel
# fallbacks. A localhost entry is demoted below all of these regardless of kind.
_SETUP_SOURCE_BAND = {
    "mdns": 0,
    "local": 1,
    "hotspot": 3,
    "usb": 4,
    "cloud": 5,
}
_LOCALHOST_BAND = 90
_NON_SETUP_BAND = 50


def _url_band(item: SetupAccessUrl) -> int:
    """The sort band for one access URL (lower = earlier)."""
    if _is_localhost_url(item.url):
        return _LOCALHOST_BAND
    if item.kind == "setup":
        return _SETUP_SOURCE_BAND.get(item.source, 6)
    return _NON_SETUP_BAND


def _prioritize_access_urls(urls: list[SetupAccessUrl]) -> list[SetupAccessUrl]:
    """Order the access URLs so a consumer can lead with a reachable address.

    Priority: mDNS ``.local`` first, then per-NIC LAN IP, then the other
    reachable fallbacks, with any ``localhost`` / ``127.0.0.1`` entry demoted to
    last. The ``primary`` flag is (re)assigned to the first non-localhost setup
    URL (the ``.local`` name when present, else the first LAN IP) and never
    points at localhost when a LAN host exists. The sort is stable, so entries
    within a band keep their construction order.
    """
    ordered = sorted(urls, key=_url_band)
    for item in ordered:
        item.primary = False
    primary = next(
        (u for u in ordered if u.kind == "setup" and not _is_localhost_url(u.url)),
        None,
    )
    if primary is None:
        # No LAN-reachable setup URL at all (no mDNS name, no routable IPv4) —
        # fall back to the first setup entry so the payload still carries a
        # primary the consumer can render.
        primary = next((u for u in ordered if u.kind == "setup"), None)
    if primary is not None:
        primary.primary = True
    return ordered


__all__ = [
    "_dedupe_urls",
    "_prioritize_access_urls",
    "_is_localhost_url",
    "_url_band",
]
