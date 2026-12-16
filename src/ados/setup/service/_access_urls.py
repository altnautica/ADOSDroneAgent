"""Access-URL composer and the video-access probe.

The dashboard sidebar consumes the resulting ``SetupAccessUrl`` list to
render setup / API / video / MAVLink / Mission Control / cloud-tunnel
links. The video probe falls back to the agent's own REST surface when
the in-process pipeline is not available.
"""

from __future__ import annotations

from typing import Any

from ados.setup.models import (
    MavlinkAccess,
    RemoteAccessStatus,
    SetupAccessUrl,
    VideoAccess,
    VideoStreamAccess,
)

from ._constants import _HOTSPOT_IP, _HOTSPOT_URL, _USB_GADGET_IP

# The local mediamtx management API. Loopback only; the ground-station
# mediamtx puts credentials on it, so there it answers non-200 and the verdict
# is not-ready.
_MEDIAMTX_PATHS_LIST = "http://127.0.0.1:9997/v3/paths/list"


async def _main_stream_ready() -> bool:
    """True when mediamtx's ``main`` path has a live publisher.

    ``main`` is the path the advertised ``/whep`` and HLS URLs address, so it is
    looked up by name and nothing else stands in for it: a ready secondary leg
    says nothing about whether the primary URL plays. Ready means ``ready`` AND a
    non-null ``source``. Unreachable, non-200, malformed, or no ``main`` listed
    all read as not ready.
    """
    import httpx

    try:
        async with httpx.AsyncClient(timeout=2.0) as client:
            resp = await client.get(_MEDIAMTX_PATHS_LIST)
        if resp.status_code != 200:
            return False
        data = resp.json()
    except Exception:  # noqa: BLE001 — any transport or parse failure is not ready
        return False
    items = data.get("items") if isinstance(data, dict) else None
    if not isinstance(items, list):
        return False
    main = next(
        (p for p in items if isinstance(p, dict) and p.get("name") == "main"),
        None,
    )
    if main is None:
        return False
    return main.get("ready") is True and main.get("source") is not None


def _stream_legs(config: Any) -> list[VideoStreamAccess]:
    """The per-leg video streams a node exposes, from the declared
    top-level ``cameras`` list. The primary leg (declared role ``primary`` else the
    first) is always served at the fixed ``main`` path; secondary legs keep their
    ids. An absent / empty list yields the single ``main`` stream (back-compat).
    Mirrors the Rust ``resolve_legs`` primary→``main`` normalization so the
    advertised ids match the served mediamtx paths.

    The URLs are relative to the agent's own front (``/whep?camera=<id>``,
    ``/hls/<id>/index.m3u8``), which proxies them to the loopback-only media
    server behind its credential check. A client resolves them against
    whatever host reached the agent."""
    cameras = list(getattr(config, "cameras", None) or [])

    def leg(sid: str, role: str, codec: str) -> VideoStreamAccess:
        return VideoStreamAccess(
            id=sid,
            role=role,
            codec=codec,
            whep_url=f"/whep?camera={sid}",
            hls_url=f"/hls/{sid}/index.m3u8",
        )

    if not cameras:
        return [leg("main", "", "")]
    primary_idx = next(
        (i for i, c in enumerate(cameras) if getattr(c, "role", None) == "primary"),
        0,
    )
    out: list[VideoStreamAccess] = []
    for i, c in enumerate(cameras):
        sid = "main" if i == primary_idx else str(getattr(c, "id", "") or "main")
        role = str(getattr(c, "role", "") or "")
        codec = str(getattr(c, "codec", "") or "")
        out.append(leg(sid, role, codec))
    return out


# The primary leg's WHEP and HLS paths on the agent's front.
_PRIMARY_WHEP = "/whep"
_PRIMARY_HLS = "/hls/main/index.m3u8"


# The `camera-state.json` freshness window, matching `CAMERA_STATE_FRESH_S` in
# the Rust status surface: past it the writer has stopped and the file's last
# words are not evidence of anything.
_CAMERA_STATE_FRESH_S = 300.0


def _pipeline_sidecar() -> dict[str, Any] | None:
    """The streaming pipeline's own verdict, or ``None`` when nobody is asserting one.

    ``None`` covers three cases the caller must not conflate with a verdict: no
    sidecar (ados-video has never run this boot), a sidecar past the freshness
    window (the writer stopped), and an unreadable one.
    """
    import json
    import time

    from ados.core.paths import ADOS_RUN_DIR

    try:
        doc = json.loads((ADOS_RUN_DIR / "camera-state.json").read_bytes())
    except (OSError, ValueError):
        return None
    if not isinstance(doc, dict):
        return None
    stamped = doc.get("updated_at_unix")
    if not isinstance(stamped, (int, float)):
        return None
    if time.time() - float(stamped) > _CAMERA_STATE_FRESH_S:
        return None
    return doc


def _tailnet_https_url() -> str:
    """The node's HTTPS address on its tailnet, or ``""`` when not published.

    Read from the Tailscale status sidecar; a missing, stale or unreadable
    sidecar, or a publish that is off, yields no URL.
    """
    import json
    import time

    from ados.core._paths_generated import TAILSCALE_STATUS_JSON, TAILSCALE_STATUS_MAX_AGE_MS
    from ados.core.paths import ADOS_RUN_DIR

    try:
        doc = json.loads((ADOS_RUN_DIR / TAILSCALE_STATUS_JSON).read_bytes())
    except (OSError, ValueError):
        return ""
    if not isinstance(doc, dict):
        return ""
    stamped = doc.get("updated_at_ms")
    if not isinstance(stamped, (int, float)):
        return ""
    if time.time() * 1000 - float(stamped) > TAILSCALE_STATUS_MAX_AGE_MS:
        return ""
    serve = doc.get("serve")
    if not isinstance(serve, dict) or serve.get("enabled") is not True:
        return ""
    url = serve.get("url")
    return url if isinstance(url, str) and url.startswith("https://") else ""


async def _video_access(
    runtime: Any, config: Any = None
) -> VideoAccess:
    """Build the VideoAccess slice with WebRTC WHEP + HLS URLs.

    Both are relative paths on the agent's own front (``/whep``,
    ``/hls/main/index.m3u8``): the media server binds loopback and is reached
    only through the front's credentialed proxy. The dashboard's video panel
    falls back to HLS when WHEP fails.

    When the node declares more than one video leg (``cameras``), each is
    advertised in ``streams``; the top-level ``whep_url`` / ``hls_url`` stay the
    primary (`main`) leg for back-compat.
    """
    # THE RULE, mirrored from `build_video_block_with` in ados-control: mediamtx
    # readiness is NOT evidence that video exists. Its WHEP endpoint answers with
    # zero publishers, so it proves only that mediamtx is bound. The pipeline's
    # own verdict outranks it, and a state that is not `streaming` never gets a
    # playable URL. This is the payload `ados status` prints, so a surface that
    # disagrees with `/api/status/full` is a surface that trains distrust.
    sidecar = _pipeline_sidecar()
    verdict = sidecar.get("pipeline_state") if sidecar else None
    encoder = sidecar.get("encoder") if sidecar else None
    encoder_hw = sidecar.get("encoder_hw") if sidecar else None
    if verdict == "error":
        return VideoAccess(
            state="error",
            pipeline_state="error",
            reason=(sidecar or {}).get("pipeline_reason")
            or "the video pipeline is in an error state",
            encoder=encoder,
            encoder_hw=encoder_hw,
        )

    ready = await _main_stream_ready()

    def running() -> VideoAccess:
        return VideoAccess(
            state="running",
            whep_url=_PRIMARY_WHEP,
            hls_url=_PRIMARY_HLS,
            recording=False,
            streams=_stream_legs(config),
            pipeline_state=verdict,
            encoder=encoder,
            encoder_hw=encoder_hw,
        )

    def plain(state: str) -> VideoAccess:
        return VideoAccess(
            state=state,
            pipeline_state=verdict,
            encoder=encoder,
            encoder_hw=encoder_hw,
        )

    if verdict == "streaming":
        return running() if ready else plain("connecting")
    if verdict == "starting":
        return plain("connecting")
    if verdict == "stopped":
        return plain("stopped")
    if sidecar is not None and verdict is None and ready:
        # A fresh sidecar with no verdict is an older ados-video that IS alive and
        # writing, so the previous readiness-only answer is preserved for it rather
        # than downgraded — the GCS drops video entirely for anything but `running`.
        return running()
    if _is_ground_profile(config) and ready:
        # A ground station has no local pipeline to ask: mediamtx's publisher is the
        # drone across the link, so readiness is the only local signal there is.
        return running()
    # No sidecar, or one past the freshness window: ados-video has never run this
    # boot or its writer stopped. Either way nobody is asserting a pipeline, and a
    # bound mediamtx is not a substitute. Same answer as `/api/status/full`.
    return plain("not_initialized")


def _is_ground_profile(config: Any) -> bool:
    """True on a ground station, where mediamtx's publisher is the drone and no
    local pipeline writes `camera-state.json`."""
    profile = getattr(config, "profile", None) or getattr(
        getattr(config, "agent", None), "profile", None
    )
    return str(profile or "").lower() in {"ground", "ground_station", "groundstation"}


def _mission_control_url(*, config: Any) -> str:
    """Choose a Mission Control URL to advertise.

    Priority:
    1. ``config.api.mission_control_url`` if the operator set one (e.g. a
       self-hosted build at ``http://localhost:4000`` or their own domain).
    2. The hosted Mission Control at ``https://command.altnautica.com`` — the
       canonical GCS, reachable from anywhere the drone is (a direct IP works
       there too). We never assume the operator runs a local build on :4000.
    """
    explicit = str(getattr(config.api, "mission_control_url", "") or "")
    if explicit:
        return explicit
    return "https://command.altnautica.com"


def _video_viewer_url(base_url: str, whep_url: str | None) -> str:
    """Return the browser-clickable video viewer URL.

    A relative WHEP URL is the agent's own front, where the viewer is the
    cockpit (``<base>/cockpit/``): the media server binds loopback, so its own
    player page is not reachable off-box. An absolute URL (a tunnel hostname
    fronting the media server) keeps its player page at ``/<path>/``: the WHEP
    signalling suffix is stripped because a browser cannot navigate to it.
    Returns "" when no WHEP URL is known.
    """
    if not whep_url:
        return ""
    if whep_url.startswith("/"):
        return base_url.rstrip("/") + "/cockpit/"
    base = whep_url
    if base.endswith("/whep"):
        base = base[: -len("/whep")]
    if not base.endswith("/"):
        base = base + "/"
    return base


def _setup_path(base: str) -> str:
    """Append the wizard path to a host:port base URL.

    The kind="setup" entries in access_urls are presented as "open the
    setup webapp" links in Mission Control and the local sidebar. Without
    the path, the link lands on the dashboard, so an operator who already
    finalized the wizard would get the dashboard instead of the setup
    page they asked for.
    """
    return base.rstrip("/") + "/setup"


def _usb_setup_url(*, port: int) -> str | None:
    """Best-effort USB tether setup URL.

    Only returned when the agent has actually brought up the USB gadget at
    192.168.7.1 (matched by checking the local-IPs list at call time).
    """
    return f"http://{_USB_GADGET_IP}:{port}"


def _access_urls(
    *,
    base_url: str,
    host_name: str,
    port: int,
    mdns_host: str,
    local_ips: list[str],
    video: VideoAccess,
    mavlink: MavlinkAccess,
    remote: RemoteAccessStatus,
    config: Any,
    mission_control_url: str,
    tailnet_url: str = "",
) -> list[SetupAccessUrl]:
    # The "Setup webapp" entry echoes whatever host the caller dialed (often
    # ``localhost`` when the request came from the box itself), so it is built
    # without a ``primary`` flag. The final ``_prioritize_access_urls`` pass
    # promotes the mDNS ``.local`` name (or the first LAN IP) to primary instead,
    # so a consumer never leads with a localhost URL a remote operator can't reach.
    urls: list[SetupAccessUrl] = [
        SetupAccessUrl(
            kind="setup",
            label="Setup webapp",
            url=_setup_path(base_url),
            source="local",
        ),
    ]
    if mdns_host:
        urls.append(
            SetupAccessUrl(
                kind="setup",
                label="mDNS setup",
                url=_setup_path(f"http://{mdns_host}:{port}"),
                source="mdns",
            )
        )
    # Only advertise the hotspot AP URL when the hotspot is actually up (the AP
    # IP is present locally). Advertised unconditionally, `192.168.4.1` is a dead
    # link whenever the hotspot is off — the same guard the USB gadget URL uses.
    if _HOTSPOT_IP in local_ips:
        urls.append(
            SetupAccessUrl(
                kind="setup", label="Hotspot setup", url=_setup_path(_HOTSPOT_URL), source="hotspot"
            )
        )
    urls.append(
        SetupAccessUrl(kind="api", label="Local API", url=f"{base_url}/api", source="local")
    )
    # Only advertise the USB gadget URL when the agent actually serves on
    # that IP (i.e., the gadget service has been brought up).
    if _USB_GADGET_IP in local_ips:
        usb_url = _usb_setup_url(port=port)
        if usb_url:
            urls.append(
                SetupAccessUrl(
                    kind="setup", label="USB setup", url=_setup_path(usb_url), source="usb"
                )
            )
    if mission_control_url:
        urls.append(
            SetupAccessUrl(
                kind="mission_control",
                label="Mission Control",
                url=mission_control_url,
                source=(
                    "local"
                    if ("localhost" in mission_control_url or "127.0.0.1" in mission_control_url)
                    else "configured"
                ),
            )
        )
    for ip in local_ips:
        urls.append(
            SetupAccessUrl(
                kind="setup",
                label=f"LAN setup {ip}",
                url=_setup_path(f"http://{ip}:{port}"),
                source="local",
            )
        )
    # One operator-facing video link: the cockpit on this host, which carries
    # its own stream switcher for a multi-leg node (the legs themselves ride
    # ``video.streams``).
    viewer_url = _video_viewer_url(base_url, video.whep_url)
    if viewer_url:
        urls.append(
            SetupAccessUrl(
                kind="video",
                label="Video cockpit",
                url=viewer_url,
                source="local",
            )
        )
    public_viewer_url = _video_viewer_url(base_url, video.public_whep_url)
    if public_viewer_url:
        urls.append(
            SetupAccessUrl(
                kind="video",
                label="Tunnel video viewer",
                url=public_viewer_url,
                source="cloud",
            )
        )
    if mavlink.websocket_url:
        urls.append(
            SetupAccessUrl(
                kind="mavlink",
                label="MAVLink WebSocket",
                url=mavlink.websocket_url,
                source="local",
            )
        )
    if mavlink.public_websocket_url:
        urls.append(
            SetupAccessUrl(
                kind="mavlink",
                label="Tunnel MAVLink WebSocket",
                url=mavlink.public_websocket_url,
                source="cloud",
            )
        )
    if config.remote_access.cloudflare.setup_url:
        urls.append(
            SetupAccessUrl(
                kind="setup",
                label="Tunnel setup",
                url=_setup_path(config.remote_access.cloudflare.setup_url),
                source="cloud",
            )
        )
    for url in remote.public_urls:
        urls.append(SetupAccessUrl(kind="cloud", label="Remote access", url=url, source="cloud"))
    if tailnet_url:
        urls.append(
            SetupAccessUrl(kind="remote", label="Tailscale", url=tailnet_url, source="tailscale")
        )
    return _prioritize_access_urls(_dedupe_urls(urls))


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
    "_video_access",
    "_mission_control_url",
    "_setup_path",
    "_usb_setup_url",
    "_access_urls",
    "_dedupe_urls",
    "_prioritize_access_urls",
    "_is_localhost_url",
    "_url_band",
]
