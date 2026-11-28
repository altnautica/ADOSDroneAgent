// The WHEP wire, shared by every surface that plays the agent's WebRTC video
// (byte copy in Mission Control, gated by the master
// scripts/check-cockpit-spec.sh):
//
//   POST <whep_url>  Content-Type: application/sdp  Body: <offer SDP>
//   201 Created      Location: <resource URL>        Body: <answer SDP>
//   DELETE <resource URL>                            ends the session
//
// The front authenticates `/whep` like any other data-plane route, so the
// caller passes the credential headers it holds. How a surface builds and
// watches its peer connection is its own; this module is the exchange.

/** The WHEP endpoint for one camera leg: `?camera=<id>` selects a concurrent
 *  leg on the agent's proxy; no id means the primary leg. */
export function whepUrlFor(base: string, cameraId?: string | null): string {
  if (!cameraId) return base;
  const sep = base.includes("?") ? "&" : "?";
  return `${base}${sep}camera=${encodeURIComponent(cameraId)}`;
}

/**
 * Resolve a WHEP `Location` header to an absolute URL against `base` (the
 * absolute WHEP endpoint). The agent answers with a path (`/whep/<session>`);
 * resolving against a relative endpoint threw, which silently skipped the
 * DELETE and leaked the media server's consumer slot on every teardown.
 */
export function resolveWhepResource(location: string, base: string): string | null {
  try {
    return new URL(location, base).toString();
  } catch {
    return null;
  }
}

/** The WHEP endpoint as an absolute URL: a relative one (`/whep` on the
 *  agent's own pages) resolves against the page. */
function absoluteEndpoint(whepUrl: string): string {
  const page = typeof window !== "undefined" ? window.location.href : undefined;
  try {
    return new URL(whepUrl, page).toString();
  } catch {
    return whepUrl;
  }
}

/** Resolve once `pc` has gathered its ICE candidates (the media server
 *  expects them in-band in the offer), or after `timeoutMs`. */
export function waitForIceGathering(pc: RTCPeerConnection, timeoutMs: number): Promise<void> {
  return new Promise<void>((resolve) => {
    if (pc.iceGatheringState === "complete") {
      resolve();
      return;
    }
    const done = () => {
      clearTimeout(timer);
      pc.removeEventListener("icegatheringstatechange", onChange);
      resolve();
    };
    const onChange = () => {
      if (pc.iceGatheringState === "complete") done();
    };
    const timer = setTimeout(done, timeoutMs);
    pc.addEventListener("icegatheringstatechange", onChange);
  });
}

export interface WhepOfferOptions {
  /** Credential headers for the front (`X-ADOS-Key`, a dashboard session). */
  headers: Record<string, string>;
  /** The URL the offer is POSTed to when it differs from `whepUrl` (the same
   *  endpoint with a media credential in its query). */
  offerUrl?: string;
  signal?: AbortSignal;
}

export interface WhepAnswer {
  answerSdp: string;
  /** The session resource to DELETE on teardown, or null when the server
   *  named none. */
  resourceUrl: string | null;
}

/** POST `offerSdp` to `whepUrl` and read the answer. A refusal throws with
 *  the reason in words. */
export async function postWhepOffer(whepUrl: string, offerSdp: string, opts: WhepOfferOptions): Promise<WhepAnswer> {
  const res = await fetch(opts.offerUrl ?? whepUrl, {
    method: "POST",
    headers: { "Content-Type": "application/sdp", ...opts.headers },
    body: offerSdp,
    signal: opts.signal,
  });
  if (!res.ok) {
    throw new Error(
      res.status === 404
        ? "No video stream on agent (WHEP 404, video pipeline not running)"
        : res.status === 401 || res.status === 403
          ? `WHEP request refused: ${res.status} (node API key missing or rejected)`
          : `WHEP request failed: ${res.status} ${res.statusText}`,
    );
  }
  const location = res.headers.get("Location");
  const resourceUrl = location ? resolveWhepResource(location, absoluteEndpoint(whepUrl)) : null;
  try {
    return { answerSdp: await res.text(), resourceUrl };
  } catch (err) {
    // The session exists on the server; free it rather than leak the slot.
    if (resourceUrl) void deleteWhepResource(resourceUrl, opts.headers);
    throw err;
  }
}

const DELETE_TIMEOUT_MS = 2000;

/** End a WHEP session. Fire-and-forget safe: `keepalive` lets it outlive a
 *  closing page, a short deadline of its own lets it run after the
 *  handshake's signal was aborted, and a failure is swallowed (the caller
 *  is tearing down regardless). */
export async function deleteWhepResource(resourceUrl: string, headers: Record<string, string>): Promise<void> {
  const ac = new AbortController();
  const timer = setTimeout(() => ac.abort(), DELETE_TIMEOUT_MS);
  try {
    await fetch(resourceUrl, { method: "DELETE", headers, keepalive: true, signal: ac.signal });
  } catch {
    // Tearing down regardless.
  } finally {
    clearTimeout(timer);
  }
}
